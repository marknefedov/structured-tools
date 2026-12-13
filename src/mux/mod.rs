//! One router owns the language servers, open buffers, and request IDs for
//! both protocols. I/O tasks exchange frames with it over bounded channels.
mod agent;
mod group;
use crate::{
    Result, broker,
    lsp::{self, discover_project_root, file_path, read_frame_bytes_sync},
    registry::{Registry, find_executable, resolve_command_path, user_home},
};
pub use agent::Pool;
use group::{Group, Peer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, Sender};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval, timeout};

pub fn proxy(root: Option<PathBuf>, mut command: Vec<OsString>) -> Result<()> {
    let program = Path::new(&command[0]);
    command[0] = if program.components().count() > 1 {
        resolve_command_path(&std::env::current_dir()?, program)?
    } else {
        find_executable(program.to_str().ok_or("invalid command name")?)?
    }
    .into_os_string();
    let body = read_frame_bytes_sync(&mut io::stdin().lock())?;
    let init: Value = serde_json::from_slice(&body)?;
    ensure!(init["method"] == "initialize", "expected initialize");
    let params = &init["params"];
    let folder = |uri: &Value| uri.as_str().and_then(file_path).filter(|p| p.is_dir());
    let root = match root {
        Some(dir) => {
            let canon = dir.canonicalize()?;
            ensure!(canon.is_dir(), "invalid workspace directory");
            canon
        }
        None => {
            let start = folder(&params["workspaceFolders"][0]["uri"])
                .or_else(|| folder(&params["rootUri"]))
                .unwrap_or(std::env::current_dir()?);
            discover_project_root(&start, &[], user_home().as_deref())?
        }
    };
    let mut conn = broker::socket(&root, &command)?;
    conn.set_read_timeout(None)?;
    conn.set_write_timeout(None)?;
    write!(conn, "Content-Length: {}\r\n\r\n", body.len())?;
    conn.write_all(&body)?;
    let mut tx = conn.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut tx);
        let _ = tx.shutdown(Shutdown::Write);
    });
    // Stdout may be line-buffered. Flush even when a frame ends without LF.
    let mut output = io::stdout().lock();
    let mut buf = [0; 65536];
    loop {
        let n = conn.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        output.write_all(&buf[..n])?;
        output.flush()?;
    }
}

pub(super) fn same_executable(a: &OsStr, b: &OsStr) -> bool {
    let a = lsp::simplified(Path::new(a));
    let b = lsp::simplified(Path::new(b));
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub(super) fn same_command(a: &[OsString], b: &[OsString]) -> bool {
    a.len() == b.len() && !a.is_empty() && same_executable(&a[0], &b[0]) && a[1..] == b[1..]
}

pub(super) fn command_starts_with(a: &[OsString], prefix: &[OsString]) -> bool {
    a.len() >= prefix.len()
        && !prefix.is_empty()
        && same_executable(&a[0], &prefix[0])
        && a[1..].starts_with(&prefix[1..])
}

type Id = u64;
type Out = Sender<Value>;
enum Event {
    Connect(Id, Out, Value, Vec<OsString>),
    Action(Box<dyn FnOnce(&mut Router) + Send>),
    Client(Id, Value),
    Disconnect(Id),
    Server(Id, Value),
    Stopped(Id, String),
    Shutdown,
}

pub struct Hub(Handle, JoinHandle<()>);
#[derive(Clone)]
pub struct Handle(Sender<Event>);

async fn write_frame(output: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    let data = serde_json::to_vec(&value)?;
    let header = format!("Content-Length: {}\r\n\r\n", data.len());
    timeout(Duration::from_secs(10), async {
        output.write_all(header.as_bytes()).await?;
        output.write_all(&data).await
    })
    .await??;
    Ok(())
}

impl Handle {
    pub async fn session(self, stream: TcpStream, command: Vec<OsString>) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (input, mut output) = stream.into_split();
        let mut input = BufReader::new(input);
        let init = timeout(Duration::from_secs(10), lsp::read_frame(&mut input)).await??;
        ensure!(
            init["method"] == "initialize"
                && init.get("id").is_some()
                && init["params"].is_object(),
            "invalid initialize"
        );
        let (tx, mut rx) = mpsc::channel(128);
        self.0
            .send(Event::Connect(id, tx, init, command))
            .await
            .map_err(|_| "router stopped")?;
        let read = async {
            loop {
                let msg = lsp::read_frame(&mut input).await?;
                self.0
                    .send(Event::Client(id, msg))
                    .await
                    .map_err(|_| "router stopped")?;
            }
        };
        let write = async {
            while let Some(msg) = rx.recv().await {
                write_frame(&mut output, msg).await?;
            }
            Ok(())
        };
        let result = tokio::select! { r = read => r, r = write => r };
        let _ = self.0.send(Event::Disconnect(id)).await;
        result
    }
}

impl Hub {
    pub fn new(root: PathBuf, registry: Registry) -> Self {
        let (tx, mut rx) = mpsc::channel(128);
        let handle = Handle(tx.clone());
        let task = tokio::spawn(async move {
            let mut router = Router {
                root,
                registry,
                tx,
                groups: BTreeMap::new(),
                tasks: JoinSet::new(),
                next: 0,
            };
            let mut timer = interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    event = rx.recv() => match event {
                        Some(Event::Connect(id, out, init, command)) => router.connect(id, out, init, command),
                        Some(Event::Action(f)) => f(&mut router),
                        Some(Event::Disconnect(id)) => router.disconnect(id),
                        Some(Event::Client(id, msg)) => router.client(id, msg),
                        Some(Event::Server(gid, msg)) => {
                            let mut initialized_now = false;
                            if let Some(group) = router.groups.get_mut(&gid) {
                                let was_ready = group.has_result();
                                group.server(msg);
                                group.flush();
                                initialized_now = !was_ready && group.has_result();
                            }
                            if initialized_now {
                                router.notify_executable_mismatches(gid);
                            }
                        }
                        Some(Event::Stopped(gid, reason)) => if let Some(mut group) = router.groups.remove(&gid) {
                            group.stopped(&reason);
                        },
                        Some(Event::Shutdown) | None => break,
                    },
                    _ = timer.tick() => for group in router.groups.values_mut() {
                        group.expire();
                    },
                    _ = router.tasks.join_next(), if !router.tasks.is_empty() => (),
                }
                router.groups.retain(|_, g| g.alive());
            }
            rx.close();
            router.groups.clear();
            while router.tasks.join_next().await.is_some() {}
        });
        Self(handle, task)
    }
    pub fn handle(&self) -> Handle {
        self.0.clone()
    }
    pub async fn shutdown(self) {
        let _ = self.0.0.send(Event::Shutdown).await;
        let _ = self.1.await;
    }
}

struct Router {
    root: PathBuf,
    registry: Registry,
    tx: Sender<Event>,
    groups: BTreeMap<Id, Group>,
    tasks: JoinSet<()>,
    next: Id,
}

impl Router {
    fn connect(&mut self, id: Id, out: Out, mut init: Value, command: Vec<OsString>) {
        let request_id = init["id"].take();
        let params = &mut init["params"];
        params["processId"] = json!(std::process::id());
        params.as_object_mut().unwrap().remove("workDoneToken");
        let mut peer = Peer::new(out, request_id);
        if let Some(gid) = self
            .groups
            .values()
            .find(|g| same_command(&g.command, &command) && g.compatible(params))
            .map(|g| g.gid)
        {
            let group = self.groups.get_mut(&gid).unwrap();
            group.params = params.take();
            let ready = group.has_result();
            group.attach(id, peer);
            if ready {
                self.notify_executable_mismatches(gid);
            }
            return;
        }
        let workspace_root = params["workspaceFolders"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|f| f["uri"].as_str())
            .or_else(|| params["rootUri"].as_str())
            .and_then(file_path)
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| self.root.clone());

        // An IDE may require different initialize options. Retire the matching
        // headless index for the same workspace root and re-negotiate once.
        match self.start(
            command.clone(),
            params.take(),
            false,
            workspace_root.clone(),
        ) {
            Ok(gid) => {
                let mut name = None;
                let mut role = None;
                let mut keep_warm = false;
                self.groups.retain(|&key, g| {
                    if key != gid
                        && g.headless()
                        && g.workspace_root == workspace_root
                        && (command_starts_with(&command, &g.command)
                            || command_starts_with(&g.command, &command))
                    {
                        if let Some(n) = &g.agent.name {
                            name = Some(n.clone());
                        }
                        if g.agent.role.is_some() {
                            role = g.agent.role;
                        }
                        keep_warm |= g.agent.keep_warm;
                        return false;
                    }
                    true
                });
                let group = self.groups.get_mut(&gid).unwrap();
                if let Some(name) = name {
                    group.agent.name = Some(name);
                }
                if role.is_some() {
                    group.agent.role = role;
                }
                group.agent.keep_warm |= keep_warm;
                group.attach(id, peer);
            }
            Err(e) => peer.send(crate::error(peer.init_id.clone(), -32603, &e.to_string())),
        }
    }

    fn start(
        &mut self,
        command: Vec<OsString>,
        params: Value,
        private: bool,
        workspace_root: PathBuf,
    ) -> Result<Id> {
        self.next += 1;
        let gid = self.next;
        let (out, mut rx) = mpsc::channel(256);
        let tx = self.tx.clone();
        let program = Path::new(&command[0]);
        let mut child = lsp::spawn(&workspace_root, program, &command[1..])?;
        let pid = child.inner.id().ok_or("missing child PID")?;
        let task = async move {
            let mut input = BufReader::new(child.inner.stdout.take().unwrap());
            let mut output = child.inner.stdin.take().unwrap();
            let events = tx.clone();
            let mut reader = tokio::spawn(async move {
                loop {
                    let msg = match lsp::read_frame(&mut input).await {
                        Ok(msg) => msg,
                        Err(err) => return err.to_string(),
                    };
                    if msg["id"] == "mux/shutdown" && msg.get("method").is_none() {
                        return "language server shut down".to_owned();
                    }
                    if events.send(Event::Server(gid, msg)).await.is_err() {
                        return "router stopped".to_owned();
                    }
                }
            });

            let reason = tokio::select! {
                result = &mut reader => result.unwrap_or_else(|e| e.to_string()),
                _ = async {
                    while let Some(msg) = rx.recv().await {
                        if write_frame(&mut output, msg).await.is_err() { return; }
                    }
                    let _ = write_frame(&mut output, json!({"jsonrpc":"2.0","id":"mux/shutdown","method":"shutdown","params":null})).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                } => "language server stopped reading".to_owned(),
            };
            reader.abort();
            drop(rx);
            let _ = tx.send(Event::Stopped(gid, reason)).await;
            let _ = write_frame(&mut output, json!({"jsonrpc":"2.0","method":"exit"})).await;
            drop(output);
            if timeout(Duration::from_secs(1), child.inner.wait())
                .await
                .is_err()
            {
                child.kill_tree();
                let _ = child.inner.wait().await;
            }
        };
        self.tasks.spawn(task);
        self.groups.insert(
            gid,
            Group::new(gid, out, command, pid, params, private, workspace_root),
        );
        Ok(gid)
    }

    fn group(&mut self, id: Id) -> Option<&mut Group> {
        self.groups.values_mut().find(|g| g.has(id))
    }

    fn disconnect(&mut self, id: Id) {
        if let Some(group) = self.group(id) {
            group.detach(id);
        }
    }

    fn client(&mut self, id: Id, msg: Value) {
        let Some(group) = self.group(id) else { return };
        if msg["method"] == "exit" {
            group.detach(id);
            return;
        }
        if group.must_split(id, &msg) {
            let params = group.params.clone();
            let workspace_root = group.workspace_root.clone();
            let peer = group.migrate(id, msg);
            let command = group.command.clone();
            if let Ok(gid) = self.start(command, params, true, workspace_root) {
                self.groups.get_mut(&gid).unwrap().attach(id, peer);
            }
        } else {
            group.client(id, msg);
            group.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_comparison_normalizes_platform_paths() {
        #[cfg(windows)]
        {
            assert!(same_executable(
                OsStr::new(r"\\?\A:\Dev\bin\rust-analyzer.exe"),
                OsStr::new(r"a:\dev\bin\Rust-Analyzer.exe"),
            ));
            assert!(!same_executable(
                OsStr::new(r"A:\Dev\shims\rust-analyzer.exe"),
                OsStr::new(r"A:\Dev\installs\rust-analyzer.exe"),
            ));
        }
        #[cfg(not(windows))]
        {
            assert!(same_executable(
                OsStr::new("/usr/bin/rust-analyzer"),
                OsStr::new("/usr/bin/rust-analyzer"),
            ));
            assert!(!same_executable(
                OsStr::new("/usr/bin/rust-analyzer"),
                OsStr::new("/usr/local/bin/rust-analyzer"),
            ));
        }
        let a = vec![OsString::from("/bin/srv"), OsString::from("--stdio")];
        let b = vec![
            OsString::from("/bin/srv"),
            OsString::from("--stdio"),
            OsString::from("--extra"),
        ];
        assert!(same_command(&a, &a));
        assert!(!same_command(&a, &b));
        assert!(command_starts_with(&b, &a));
        assert!(!command_starts_with(&a, &b));
    }
}
