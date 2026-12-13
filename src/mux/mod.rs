//! One router owns the language servers, open buffers, and request IDs for
//! both protocols. I/O tasks exchange frames with it over bounded channels.
mod agent;
mod group;
use crate::{
    Result, broker,
    lsp::{self, MAX_FRAME_BYTES, discover_project_root, file_path, read_frame_bytes_sync},
    registry::{Registry, is_forbidden_shim_target, resolve_command_path, user_home},
};
pub use agent::Pool;
use group::{Group, GroupSpec, Peer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, Sender};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval, timeout};

const STREAM_LSP: u8 = 1;
const STREAM_STDERR: u8 = 2;

fn read_exact_or_eof(input: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while read < buf.len() {
        match input.read(&mut buf[read..]) {
            Ok(0) if read == 0 => return Ok(false),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated broker packet header",
                ));
            }
            Ok(n) => read += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

/// Shared workspace-root selection used by both `mux::proxy` and `Router::connect`:
/// first valid local directory in `workspaceFolders`, then `rootUri`, then `fallback`.
pub(crate) fn select_workspace_root(params: &Value, fallback: &Path) -> PathBuf {
    let valid_dir = |uri: &Value| {
        uri.as_str()
            .and_then(file_path)
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| p.is_dir())
    };
    if let Some(folders) = params["workspaceFolders"].as_array() {
        for folder in folders {
            if let Some(dir) = valid_dir(&folder["uri"]) {
                return dir;
            }
        }
    }
    valid_dir(&params["rootUri"]).unwrap_or_else(|| fallback.to_path_buf())
}

pub enum ProxyTarget {
    Explicit(OsString),
    ManagedShim { server: String, launcher: String },
}

pub fn proxy(root: Option<PathBuf>, mut command: Vec<OsString>) -> Result<()> {
    let program = command.remove(0);
    proxy_with_target(root, ProxyTarget::Explicit(program), command)
}

pub fn proxy_shim(server: String, launcher: String, args: Vec<OsString>) -> Result<()> {
    proxy_with_target(None, ProxyTarget::ManagedShim { server, launcher }, args)
}

fn write_framed_init_error(id: &Value, message: &str) {
    let reply = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32603,
            "message": message,
            "data": { "retry": false },
        }
    });
    if let Ok(data) = serde_json::to_vec(&reply) {
        let mut output = io::stdout().lock();
        let _ = write!(output, "Content-Length: {}\r\n\r\n", data.len())
            .and_then(|()| output.write_all(&data))
            .and_then(|()| output.flush());
    }
}

fn prepare_proxy_connection(
    root: Option<PathBuf>,
    target: ProxyTarget,
    args: Vec<OsString>,
    params: &Value,
) -> Result<std::net::TcpStream> {
    let cwd = std::env::current_dir()?;
    let selected_ws = select_workspace_root(params, &cwd);
    let broker_root = match root {
        Some(dir) => {
            let canon = dir.canonicalize()?;
            ensure!(canon.is_dir(), "invalid workspace directory");
            canon
        }
        None => discover_project_root(&selected_ws, &[], user_home().as_deref())?,
    };
    let effective_ws = if selected_ws.starts_with(&broker_root) {
        selected_ws
    } else {
        broker_root.clone()
    };

    let resolved_exe = match target {
        ProxyTarget::Explicit(raw_program) => {
            let program = Path::new(&raw_program);
            if program.components().count() > 1 {
                let resolved = resolve_command_path(&cwd, program)?;
                let shim_dir = crate::shim::shim_dir().ok().flatten();
                ensure!(
                    !is_forbidden_shim_target(&resolved, shim_dir.as_deref()),
                    "cannot proxy structured-tools shim {}; pass the real language server executable instead",
                    resolved.display()
                );
                resolved
            } else {
                let key = program.to_str().ok_or("invalid command name")?;
                let registry = Registry::load(&broker_root)?;
                registry.resolve_proxy_executable(key, &effective_ws)?
            }
        }
        ProxyTarget::ManagedShim { server, launcher } => {
            let registry = Registry::load(&broker_root)?;
            registry.resolve_shim_executable(&server, &launcher, &effective_ws)?
        }
    };

    let mut command = Vec::with_capacity(args.len() + 1);
    command.push(resolved_exe.into_os_string());
    command.extend(args);
    broker::socket(&broker_root, &command)
}

fn proxy_with_target(
    root: Option<PathBuf>,
    target: ProxyTarget,
    args: Vec<OsString>,
) -> Result<()> {
    let body = read_frame_bytes_sync(&mut io::stdin().lock())?;
    let init: Value = serde_json::from_slice(&body)?;
    ensure!(init["method"] == "initialize", "expected initialize");
    let init_id = init.get("id").filter(|v| !v.is_null()).cloned();
    let params = &init["params"];
    let mut conn = match prepare_proxy_connection(root, target, args, params) {
        Ok(conn) => conn,
        Err(err) => {
            if let Some(id) = init_id.as_ref() {
                write_framed_init_error(id, &err.to_string());
            }
            return Err(err);
        }
    };
    conn.set_read_timeout(None)?;
    conn.set_write_timeout(None)?;
    write!(conn, "Content-Length: {}\r\n\r\n", body.len())?;
    conn.write_all(&body)?;
    let mut tx = conn.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut tx);
        let _ = tx.shutdown(Shutdown::Write);
    });
    // Forward server stderr on a dedicated bounded channel so a slow or unread stderr
    // pipe never blocks LSP frames on stdout.
    let (err_tx, err_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    let (err_done_tx, err_done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut stderr = io::stderr().lock();
        while let Ok(chunk) = err_rx.recv() {
            if stderr.write_all(&chunk).is_err() || stderr.flush().is_err() {
                break;
            }
        }
        let _ = err_done_tx.send(());
    });
    // Stdout may be line-buffered. Flush even when a frame ends without LF.
    let mut output = io::stdout().lock();
    let mut header = [0u8; 5];
    let mut lsp_buf = Vec::new();
    let result: Result<()> = loop {
        match read_exact_or_eof(&mut conn, &mut header) {
            Ok(false) => break Ok(()),
            Ok(true) => {}
            Err(err) => break Err(err.into()),
        }
        let kind = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_FRAME_BYTES {
            break Err("broker packet exceeds 16 MiB".into());
        }
        match kind {
            STREAM_LSP => {
                lsp_buf.resize(len, 0);
                if let Err(err) = conn.read_exact(&mut lsp_buf) {
                    break Err(err.into());
                }
                if let Err(err) = write!(output, "Content-Length: {}\r\n\r\n", lsp_buf.len())
                    .and_then(|()| output.write_all(&lsp_buf))
                    .and_then(|()| output.flush())
                {
                    break Err(err.into());
                }
            }
            STREAM_STDERR => {
                let mut chunk = vec![0u8; len];
                if let Err(err) = conn.read_exact(&mut chunk) {
                    break Err(err.into());
                }
                let _ = err_tx.try_send(chunk);
            }
            _ => break Err(format!("invalid broker stream tag {kind}").into()),
        }
    };
    drop(err_tx);
    let _ = err_done_rx.recv_timeout(Duration::from_millis(200));
    result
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
type StderrOut = Sender<Arc<Vec<u8>>>;
enum Event {
    Connect(Id, Out, StderrOut, Value, Vec<OsString>),
    Action(Box<dyn FnOnce(&mut Router) + Send>),
    Client(Id, Value),
    Disconnect(Id),
    Server(Id, Value),
    ServerStderr(Id, Arc<Vec<u8>>),
    DrainUpstream(Id),
    Stopped(Id, String),
    Shutdown,
}

pub struct Hub(Handle, JoinHandle<()>);
#[derive(Clone)]
pub struct Handle(Sender<Event>);

async fn write_frame_timeout(
    output: &mut (impl AsyncWrite + Unpin),
    value: Value,
    limit: Duration,
) -> Result<()> {
    let data = serde_json::to_vec(&value)?;
    let header = format!("Content-Length: {}\r\n\r\n", data.len());
    timeout(limit, async {
        output.write_all(header.as_bytes()).await?;
        output.write_all(&data).await
    })
    .await??;
    Ok(())
}

async fn write_frame(output: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    write_frame_timeout(output, value, Duration::from_secs(10)).await
}

async fn write_packet(output: &mut (impl AsyncWrite + Unpin), kind: u8, data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).map_err(|_| "broker packet exceeds u32::MAX")?;
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..].copy_from_slice(&len.to_be_bytes());
    timeout(Duration::from_secs(10), async {
        output.write_all(&header).await?;
        output.write_all(data).await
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
        let (tx, mut rx) = mpsc::channel(1024);
        let (stderr_tx, mut stderr_rx) = mpsc::channel::<Arc<Vec<u8>>>(64);
        self.0
            .send(Event::Connect(id, tx, stderr_tx, init, command))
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
            let mut stderr_open = true;
            loop {
                tokio::select! {
                    biased;
                    msg = rx.recv() => match msg {
                        Some(msg) => {
                            let data = serde_json::to_vec(&msg)?;
                            write_packet(&mut output, STREAM_LSP, &data).await?;
                        }
                        None => {
                            while let Ok(chunk) = stderr_rx.try_recv() {
                                if !chunk.is_empty() {
                                    let _ = write_packet(&mut output, STREAM_STDERR, &chunk).await;
                                }
                            }
                            return Ok(());
                        }
                    },
                    chunk = stderr_rx.recv(), if stderr_open => match chunk {
                        Some(chunk) => {
                            if !chunk.is_empty() {
                                write_packet(&mut output, STREAM_STDERR, &chunk).await?;
                            }
                        }
                        None => stderr_open = false,
                    }
                }
            }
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
                registry: Arc::new(registry),
                tx,
                groups: BTreeMap::new(),
                tasks: JoinSet::new(),
                next: 0,
            };
            let mut timer = interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    event = rx.recv() => match event {
                        Some(Event::Connect(id, out, stderr, init, command)) => router.connect(id, out, stderr, init, command),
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
                        Some(Event::ServerStderr(gid, chunk)) => if let Some(group) = router.groups.get(&gid) {
                            group.stderr(chunk);
                        },
                        Some(Event::DrainUpstream(gid)) => if let Some(group) = router.groups.get_mut(&gid) {
                            group.drain_upstream();
                        },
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
                router.evict_warm_headless();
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
    registry: Arc<Registry>,
    tx: Sender<Event>,
    groups: BTreeMap<Id, Group>,
    tasks: JoinSet<()>,
    next: Id,
}

impl Router {
    fn connect(
        &mut self,
        id: Id,
        out: Out,
        stderr: StderrOut,
        mut init: Value,
        command: Vec<OsString>,
    ) {
        let request_id = init["id"].take();
        let params = &mut init["params"];
        params["processId"] = json!(std::process::id());
        let init_token = params
            .as_object_mut()
            .unwrap()
            .remove("workDoneToken")
            .filter(|v| !v.is_null());
        let mut peer = Peer::new(out, stderr, request_id, params.clone());
        if let Some(gid) = self
            .groups
            .values()
            .find(|g| same_command(&g.command, &command) && g.compatible(params))
            .map(|g| g.gid)
        {
            let group = self.groups.get_mut(&gid).unwrap();
            let ready = group.has_result();
            group.attach(id, peer);
            if ready {
                self.notify_executable_mismatches(gid);
            }
            return;
        }
        let workspace_root = select_workspace_root(params, &self.root);

        // An IDE may require different initialize options. Retire the matching
        // headless index for the same workspace root and re-negotiate once.
        match self.start(
            command.clone(),
            params.take(),
            false,
            workspace_root.clone(),
            init_token.map(|token| (id, token)),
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
        init_token: Option<(Id, Value)>,
    ) -> Result<Id> {
        self.next += 1;
        let gid = self.next;
        let (out, mut rx) = mpsc::channel(256);
        let tx = self.tx.clone();
        let program = Path::new(&command[0]);
        let mut child = lsp::spawn(&workspace_root, program, &command[1..])?;
        let pid = child.inner.id().ok_or("missing child PID")?;
        let group = Group::new(
            gid,
            out,
            GroupSpec {
                command,
                pid,
                params,
                private,
                workspace_root,
                init_token,
            },
        );
        let out_waiting = group.out_waiting();
        self.groups.insert(gid, group);
        let task = async move {
            let mut input = BufReader::new(child.inner.stdout.take().unwrap());
            let mut output = child.inner.stdin.take().unwrap();
            let mut stderr = child.inner.stderr.take().unwrap();
            let events = tx.clone();
            let mut reader = tokio::spawn(async move {
                loop {
                    let msg = match lsp::read_frame(&mut input).await {
                        Ok(msg) => msg,
                        Err(err) => return (err.to_string(), false),
                    };
                    if msg["id"] == "mux/shutdown" && msg.get("method").is_none() {
                        return ("language server shut down".to_owned(), true);
                    }
                    // If the router is already shutting down, keep draining frames
                    // until the server replies to `mux/shutdown` (or writer's timeout fires).
                    let _ = events.send(Event::Server(gid, msg)).await;
                }
            });
            let err_events = tx.clone();
            let mut stderr_reader = tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    match stderr.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            let _ = err_events
                                .try_send(Event::ServerStderr(gid, Arc::new(buf[..n].to_vec())));
                        }
                    }
                }
            });

            let wake_events = tx.clone();
            let mut send_exit = false;
            let reason = tokio::select! {
                result = &mut reader => match result {
                    Ok((reason, got_shutdown)) => {
                        send_exit = got_shutdown;
                        reason
                    }
                    Err(e) => e.to_string(),
                },
                shutdown_sent = async {
                    while let Some(msg) = rx.recv().await {
                        if write_frame(&mut output, msg).await.is_err() {
                            return false;
                        }
                        if rx.len() <= 128
                            && out_waiting.swap(false, Ordering::AcqRel)
                            && wake_events.try_send(Event::DrainUpstream(gid)).is_err()
                        {
                            out_waiting.store(true, Ordering::Release);
                        }
                    }
                    if write_frame_timeout(
                        &mut output,
                        json!({"jsonrpc":"2.0","id":"mux/shutdown","method":"shutdown","params":null}),
                        Duration::from_secs(1),
                    )
                    .await
                    .is_err()
                    {
                        return false;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    true
                } => {
                    send_exit = shutdown_sent;
                    "language server stopped reading".to_owned()
                }
            };
            reader.abort();
            drop(rx);
            let _ = timeout(Duration::from_millis(50), &mut stderr_reader).await;
            stderr_reader.abort();
            let _ = tx.send(Event::Stopped(gid, reason)).await;
            if send_exit {
                let _ = write_frame_timeout(
                    &mut output,
                    json!({"jsonrpc":"2.0","method":"exit"}),
                    Duration::from_secs(1),
                )
                .await;
            }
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
            if group.has_unsynced(id) {
                group.detach(id);
                return;
            }
            let params = group.peer_params(id);
            let workspace_root = group.workspace_root.clone();
            let peer = group.migrate(id, msg);
            let command = group.command.clone();
            if let Ok(gid) = self.start(command, params, true, workspace_root, None) {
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
