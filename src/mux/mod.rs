//! One router owns the language servers, open buffers and request IDs for
//! both protocols. I/O tasks exchange frames with it over bounded channels.
mod agent;
mod group;
use crate::{broker, lsp};
pub use agent::Pool;
use anyhow::{Context, Result, ensure};
use group::{Group, Peer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, Sender};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval, timeout};

fn first_frame(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut headers = input.by_ref().take(8192);
    let mut length = None;
    loop {
        let mut line = String::new();
        ensure!(
            headers.read_line(&mut line)? > 0,
            "missing initialize frame"
        );
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((key, n)) = line.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(n.trim().parse::<usize>()?);
        }
    }
    let n = length.context("missing Content-Length")?;
    ensure!(n <= 16 * 1024 * 1024, "initialize exceeds 16 MiB");
    let mut body = vec![0; n];
    input.read_exact(&mut body)?;
    Ok(body)
}

pub fn proxy(root: Option<PathBuf>, mut command: Vec<OsString>) -> Result<()> {
    let program = Path::new(&command[0]);
    command[0] = if program.components().count() > 1 {
        std::path::absolute(program)?
    } else {
        lsp::executable(program.to_str().context("invalid command name")?)?
    }
    .into_os_string();
    let body = first_frame(&mut io::stdin().lock())?;
    let init: Value = serde_json::from_slice(&body)?;
    ensure!(init["method"] == "initialize", "expected initialize");
    let params = &init["params"];
    let folder = |uri: &Value| {
        url::Url::parse(uri.as_str()?)
            .ok()?
            .to_file_path()
            .ok()
            .filter(|p| p.is_dir())
    };
    let root = root
        .or_else(|| folder(&params["workspaceFolders"][0]["uri"]))
        .or_else(|| folder(&params["rootUri"]))
        .unwrap_or(std::env::current_dir()?)
        .canonicalize()?;
    ensure!(root.is_dir(), "invalid workspace directory");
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
            .map_err(|_| anyhow::anyhow!("router stopped"))?;
        let read = async {
            loop {
                let msg = lsp::read_frame(&mut input).await?;
                self.0
                    .send(Event::Client(id, msg))
                    .await
                    .map_err(|_| anyhow::anyhow!("router stopped"))?;
            }
        };
        let write = async {
            while let Some(msg) = rx.recv().await {
                write_frame(&mut output, msg).await?;
            }
            Ok(())
        };
        let result = tokio::select! {r=read=>r,r=write=>r};
        let _ = self.0.send(Event::Disconnect(id)).await;
        result
    }
}

impl Hub {
    pub fn new(root: PathBuf) -> Self {
        let (tx, mut rx) = mpsc::channel(128);
        let handle = Handle(tx.clone());
        let task = tokio::spawn(async move {
            let mut router = Router {
                root,
                tx,
                groups: BTreeMap::new(),
                tasks: JoinSet::new(),
                next: 0,
            };
            let mut timer = interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    event=rx.recv()=>match event{
                        Some(Event::Connect(id,out,init,command))=>router.connect(id,out,init,command),
                        Some(Event::Action(f))=>f(&mut router),
                        Some(Event::Disconnect(id))=>router.disconnect(id),
                        Some(Event::Client(id,msg))=>router.client(id,msg),
                        Some(Event::Server(gid,msg))=>if let Some(group)=router.groups.get_mut(&gid){group.server(msg);group.flush();},
                        Some(Event::Stopped(gid,reason))=>if let Some(mut group)=router.groups.remove(&gid){group.stopped(&reason);},
                        Some(Event::Shutdown)|None=>break,
                    },
                    _=timer.tick()=>for group in router.groups.values_mut(){group.expire();},
                    _=router.tasks.join_next(),if !router.tasks.is_empty()=>(),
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
        if let Some(group) = self
            .groups
            .values_mut()
            .find(|g| g.command == command && g.compatible(params, &self.root))
        {
            group.params = params.take();
            group.attach(id, peer);
            return;
        }
        // An IDE may require different initialize options. Retire the
        // headless index and negotiate once with the editor's capabilities.
        match self.start(command.clone(), params.take(), false) {
            Ok(gid) => {
                let mut language = None;
                self.groups.retain(|&key, g| {
                    if key != gid && g.command[0] == command[0] && g.headless() {
                        language = g.agent.language;
                        return false;
                    }
                    true
                });
                let group = self.groups.get_mut(&gid).unwrap();
                group.agent.language = language;
                group.attach(id, peer);
            }
            Err(e) => peer.send(crate::error(
                peer.init_id.clone(),
                -32603,
                &format!("{e:#}"),
            )),
        }
    }

    fn start(&mut self, command: Vec<OsString>, params: Value, private: bool) -> Result<Id> {
        self.next += 1;
        let gid = self.next;
        let (out, mut rx) = mpsc::channel(256);
        let tx = self.tx.clone();
        let program = Path::new(&command[0]);
        let mut child = lsp::spawn(&self.root, program, &command[1..])?;
        let pid = child.id().context("missing child PID")?;
        let task = async move {
            let mut input = BufReader::new(child.stdout().take().unwrap());
            let mut output = child.stdin().take().unwrap();
            let mut stderr = child.stderr().take().unwrap();
            let drain = tokio::spawn(async move {
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            });
            let events = tx.clone();
            let mut reader = tokio::spawn(async move {
                loop {
                    let msg = match lsp::read_frame(&mut input).await {
                        Ok(msg) => msg,
                        Err(err) => return format!("{err:#}"),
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
                result=&mut reader=>result.unwrap_or_else(|e|e.to_string()),
                _=async{
                    while let Some(msg)=rx.recv().await{
                        if write_frame(&mut output,msg).await.is_err(){return;}
                    }
                    let _=write_frame(&mut output,json!({"jsonrpc":"2.0","id":"mux/shutdown","method":"shutdown","params":null})).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }=>"language server stopped reading".to_owned(),
            };
            reader.abort();
            drop(rx);
            let _ = tx.send(Event::Stopped(gid, reason)).await;
            let _ = write_frame(&mut output, json!({"jsonrpc":"2.0","method":"exit"})).await;
            drop(output);
            if timeout(Duration::from_secs(1), child.wait()).await.is_err() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            drain.abort();
        };
        self.tasks.spawn(task);
        self.groups
            .insert(gid, Group::new(gid, out, command, pid, params, private));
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
            let peer = group.migrate(id, msg);
            let command = group.command.clone();
            if let Ok(gid) = self.start(command, params, true) {
                self.groups.get_mut(&gid).unwrap().attach(id, peer);
            }
        } else {
            group.client(id, msg);
            group.flush();
        }
    }
}
