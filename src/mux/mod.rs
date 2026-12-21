mod agent;
mod group;
use crate::lsp::{self, MAX_FRAME_BYTES, simplified};
use crate::registry::{self, Registry};
use crate::{Result, broker, error};
pub use agent::Pool;
use group::{Group, Peer, Revisions};
pub(crate) use group::{INDEXING, request_limit};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
pub(crate) fn select_workspace_root(params: &Value, fallback: &Path) -> PathBuf {
    let fs = group::array(&params["workspaceFolders"]);
    let mut uris = fs.iter().map(|f| &f["uri"]).chain([&params["rootUri"]]);
    let dir = uris.find_map(|u| group::local(u).filter(|p| p.is_dir()));
    dir.unwrap_or_else(|| fallback.to_owned())
}
pub fn proxy(mut command: Vec<OsString>) -> Result<()> {
    ensure!(!command.is_empty(), "expected language server command");
    let prog = command.remove(0);
    run_proxy(command, |root, ws| {
        let p = Path::new(&prog);
        if p.components().count() == 1 {
            let name = p.to_str().ok_or("invalid command name")?;
            return Registry::load(root)?.resolve_proxy_executable(name, ws);
        }
        let exe = registry::resolve_command_path(&std::env::current_dir()?, p)?;
        let shim = crate::shim::shim_dir().ok().flatten();
        let bad = registry::is_forbidden_shim_target(&exe, shim.as_deref());
        let d = exe.display();
        ensure!(
            !bad,
            "cannot proxy structured-tools shim {d}. Pass the real language server executable instead"
        );
        Ok(exe)
    })
}
pub fn proxy_shim(server: String, launcher: String, args: Vec<OsString>) -> Result<()> {
    run_proxy(args, |root, ws| {
        Registry::load(root)?.resolve_shim_executable(&server, &launcher, ws)
    })
}
fn frame(mut out: impl Write, data: &[u8]) -> io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n", data.len())?;
    out.write_all(data)?;
    out.flush()
}
fn validate_init(v: &Value) -> Result<()> {
    let ok = v["method"] == "initialize" && !v["id"].is_null() && v["params"].is_object();
    ensure!(ok, "invalid initialize");
    Ok(())
}
fn run_proxy(mut a: Vec<OsString>, f: impl FnOnce(&Path, &Path) -> Result<PathBuf>) -> Result<()> {
    let body = lsp::read_frame_bytes_sync(&mut io::stdin().lock())?;
    let init: Value = serde_json::from_slice(&body)?;
    validate_init(&init)?;
    let mut conn = (|| -> Result<_> {
        let ws = select_workspace_root(&init["params"], &std::env::current_dir()?);
        let root = lsp::discover_project_root(&ws, &[], registry::user_home().as_deref(), None)?;
        a.insert(0, f(&root, &ws)?.into_os_string());
        broker::socket(&root, &a)
    })()
    .inspect_err(|err| {
        let r = json!({"jsonrpc":"2.0","id":init["id"],"error":{"code":-32603,"message":err.to_string(),"data":{"retry":false}}});
        _ = frame(io::stdout().lock(), r.to_string().as_bytes());
    })?;
    conn.set_read_timeout(None)?;
    conn.set_write_timeout(None)?;
    frame(&conn, &body)?;
    let mut tx = conn.try_clone()?;
    std::thread::spawn(move || {
        _ = io::copy(&mut io::stdin().lock(), &mut tx);
        _ = tx.shutdown(std::net::Shutdown::Write);
    });
    let (errors, rx) = std::sync::mpsc::sync_channel(64);
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut err = io::stderr().lock();
        let f = |c: Vec<u8>| err.write_all(&c).and_then(|_| err.flush());
        _ = rx.into_iter().try_for_each(f);
        _ = done.send(());
    });
    let (mut out, mut h) = (io::stdout().lock(), [0; 5]);
    while conn.read(&mut h[..1])? != 0 {
        conn.read_exact(&mut h[1..])?;
        let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
        ensure!(len <= MAX_FRAME_BYTES, "broker packet exceeds 16 MiB");
        let mut bytes = vec![0; len];
        conn.read_exact(&mut bytes)?;
        match h[0] {
            1 => frame(&mut out, &bytes)?,
            2 => _ = errors.try_send(bytes),
            tag => return Err(format!("invalid broker stream tag {tag}").into()),
        }
    }
    drop(errors);
    _ = wait.recv_timeout(Duration::from_millis(200));
    Ok(())
}
fn same_executable(a: &OsStr, b: &OsStr) -> bool {
    let (a, b) = (simplified(Path::new(a)), simplified(Path::new(b)));
    let (sa, sb) = (a.to_string_lossy(), b.to_string_lossy());
    a == b || cfg!(windows) && sa.eq_ignore_ascii_case(&sb)
}
fn command_starts_with(a: &[OsString], b: &[OsString]) -> bool {
    !b.is_empty() && !a.is_empty() && same_executable(&a[0], &b[0]) && a[1..].starts_with(&b[1..])
}
fn same_command(a: &[OsString], b: &[OsString]) -> bool {
    a.len() == b.len() && command_starts_with(a, b)
}
type Id = u64;
type Frame = (Vec<u8>, OwnedSemaphorePermit);
type Inbox = mpsc::Receiver<Frame>;
type Tok = Option<(Id, Value)>;
type Event = Option<Box<dyn FnOnce(&mut Router) + Send>>;
const QUEUE_BYTES: usize = 64 << 20;
const IO_LIMIT: Duration = Duration::from_secs(10);
const GRACE: Duration = Duration::from_secs(1);
fn act(f: impl FnOnce(&mut Router) + Send + 'static) -> Event {
    Some(Box::new(f))
}
// Queue serialized frames (tx, bytes, limit, failed) so permits account for actual buffered bytes.
struct Out(mpsc::Sender<Frame>, Arc<Semaphore>, usize, bool);
impl Out {
    fn new(limit: usize) -> (Self, Inbox) {
        let (tx, rx) = mpsc::channel(limit);
        let out = Self(tx, Arc::new(Semaphore::new(QUEUE_BYTES)), limit, false);
        (out, rx)
    }
    fn push(&mut self, data: Vec<u8>) {
        let used = self.0.max_capacity() - self.0.capacity();
        if self.3 || data.len() > MAX_FRAME_BYTES || used >= self.2 {
            self.3 = true;
            return;
        }
        let permit = self.1.clone().try_acquire_many_owned(data.len() as u32);
        self.3 = !permit.is_ok_and(|p| self.0.try_send((data, p)).is_ok());
    }
    fn send(&mut self, msg: Value) {
        self.push(msg.to_string().into_bytes())
    }
}
pub struct Hub(Handle, tokio::task::JoinHandle<()>);
#[derive(Clone)]
pub struct Handle(mpsc::Sender<Event>);
async fn write<W: AsyncWrite + Unpin>(w: &mut W, h: &[u8], b: &[u8], t: Duration) -> Result<()> {
    let hdr = format!("Content-Length: {}\r\n\r\n", b.len());
    let h = if h.is_empty() { hdr.as_bytes() } else { h };
    tokio::time::timeout(t, async {
        w.write_all(h).await?;
        w.write_all(b).await
    })
    .await??;
    Ok(())
}
impl Handle {
    pub async fn session(self, stream: tokio::net::TcpStream, cmd: Vec<OsString>) -> Result<()> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (input, mut output) = stream.into_split();
        let mut input = BufReader::new(input);
        let mut init = tokio::time::timeout(IO_LIMIT, lsp::read_frame(&mut input)).await??;
        validate_init(&init)?;
        let ((out, mut rx), (stderr, mut errors)) = (Out::new(9216), mpsc::channel(64));
        let peer = Peer::new(out, stderr, init["id"].take(), init["params"].take());
        let (tx, err) = (&self.0, |_| "router stopped");
        let m = act(move |r| r.connect(id, peer, cmd));
        tx.send(m).await.map_err(err)?;
        let read = async {
            loop {
                let m = lsp::read_frame(&mut input).await?;
                tx.send(act(move |r| r.client(id, m))).await.map_err(err)?;
            }
        };
        let writer = async {
            loop {
                let (tag, data) = tokio::select! {
                    biased;
                    f = rx.recv() => if let Some((b, _)) = f { (1, Arc::new(b)) }
                        else if let Ok(b) = errors.try_recv() { (2, b) } else { return Ok(()) },
                    Some(b) = errors.recv() => (2, b),
                };
                let n = (data.len() as u32).to_be_bytes();
                write(&mut output, &[tag, n[0], n[1], n[2], n[3]], &data, IO_LIMIT).await?;
            }
        };
        let res: Result<()> = tokio::select! { r = read => r, r = writer => r };
        _ = tx
            .send(act(move |r| r.client(id, json!({"method":"exit"}))))
            .await;
        res
    }
}
impl Hub {
    pub fn new(root: PathBuf, registry: Registry) -> Self {
        let (tx, mut rx) = mpsc::channel(128);
        let handle = Handle(tx.clone());
        let task = tokio::spawn(async move {
            let mut r = Router {
                root,
                registry: Arc::new(registry),
                tx,
                groups: BTreeMap::new(),
                tasks: tokio::task::JoinSet::new(),
                next: 0,
                revisions: Arc::default(),
            };
            let mut timer = tokio::time::interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    ev = rx.recv() => match ev { Some(Some(f)) => f(&mut r), _ => break },
                    _ = timer.tick() => {
                        r.evict_warm_headless();
                        let dead: Vec<_> = r.groups.iter_mut().filter_map(|(&id, g)| (!g.tick()).then_some(id)).collect();
                        for id in dead {
                            let why = r.groups[&id].failure.clone();
                            r.remove_group(id, why.as_deref().unwrap_or("language server session stopped"));
                        }
                    },
                    _ = r.tasks.join_next(), if !r.tasks.is_empty() => {}
                }
            }
            rx.close();
            while let Some(&id) = r.groups.keys().next() {
                r.remove_group(id, "broker stopped");
            }
            while r.tasks.join_next().await.is_some() {}
        });
        Self(handle, task)
    }
    pub fn handle(&self) -> Handle {
        self.0.clone()
    }
    pub async fn shutdown(self) {
        _ = self.0.0.send(None).await;
        _ = self.1.await;
    }
}
struct Router {
    root: PathBuf,
    registry: Arc<Registry>,
    tx: mpsc::Sender<Event>,
    groups: BTreeMap<Id, Group>,
    tasks: tokio::task::JoinSet<()>,
    next: Id,
    revisions: Arc<Mutex<Revisions>>,
}
impl Router {
    fn remove_group(&mut self, gid: Id, reason: &str) -> Option<Group> {
        let mut group = self.groups.remove(&gid)?;
        group.stopped(reason);
        Some(group)
    }
    fn connect(&mut self, id: Id, mut peer: Peer, cmd: Vec<OsString>) {
        peer.params["processId"] = json!(std::process::id());
        let tok = peer.params.as_object_mut().unwrap().remove("workDoneToken");
        let tok = tok.filter(|t| !t.is_null()).map(|t| (id, t));
        for g in self.groups.values_mut() {
            if g.compatible(&cmd, &peer.params) {
                let gid = g.gid;
                if g.attach(id, peer, false) {
                    self.notify_executable_mismatches(gid);
                }
                return;
            }
        }
        let root = select_workspace_root(&peer.params, &self.root);
        let mut old = vec![];
        for (&gid, g) in &self.groups {
            let c = &g.command;
            let hit = command_starts_with(&cmd, c) || command_starts_with(c, &cmd);
            if g.headless() && g.workspace_root == root && hit {
                old.push(gid);
            }
        }
        let gid = match self.start(cmd, peer.params.clone(), root, tok) {
            Ok(gid) => gid,
            Err(e) => return peer.fail(e),
        };
        for old_id in old {
            let o = self.remove_group(old_id, "replaced by editor").unwrap();
            let g = self.groups.get_mut(&gid).unwrap();
            (g.name, g.role) = (o.name.or_else(|| g.name.take()), o.role.or(g.role));
            g.keep_warm |= o.keep_warm;
        }
        self.groups.get_mut(&gid).unwrap().attach(id, peer, false);
    }
    fn start(&mut self, cmd: Vec<OsString>, p: Value, root: PathBuf, tok: Tok) -> Result<Id> {
        self.next += 1;
        let (gid, (prog, args)) = (self.next, cmd.split_first().ok_or("empty command")?);
        let child = lsp::spawn(&root, Path::new(prog), args)?;
        let pid = child.id().ok_or("missing child PID")?;
        let (out, rx) = Out::new(8448);
        let mut g = Group::new(gid, out, cmd, pid, root, self.revisions.clone());
        g.begin(p, tok);
        self.groups.insert(gid, g);
        self.tasks.spawn(serve(gid, child, rx, self.tx.clone()));
        Ok(gid)
    }
    fn client(&mut self, id: Id, msg: Value) {
        let Some(g) = self.groups.values_mut().find(|g| g.peers.contains_key(&id)) else {
            return;
        };
        let gid = g.gid;
        if msg["method"] == "exit" {
            g.detach(id);
            if g.headless() && (g.private || !g.keep_warm) {
                self.remove_group(gid, "editor disconnected");
            }
        } else if !g.must_split(id, &msg) {
            g.client(id, msg);
            g.flush();
        } else {
            let (cmd, root) = (g.command.clone(), g.workspace_root.clone());
            let mut peer = g.migrate(id, msg);
            if peer.desynced.is_empty() {
                match self.start(cmd, peer.params.clone(), root, None) {
                    Ok(gid) => _ = self.groups.get_mut(&gid).unwrap().attach(id, peer, true),
                    Err(e) => peer.fail(e),
                }
            }
        }
    }
}
async fn serve(gid: Id, mut child: lsp::Child, mut rx: Inbox, tx: mpsc::Sender<Event>) {
    let mut input = BufReader::new(child.take_stdout().unwrap());
    let (mut out, mut err) = (child.take_stdin().unwrap(), child.take_stderr().unwrap());
    let ev = tx.clone();
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let log = tail.clone();
    let mut errors = tokio::spawn(async move {
        let mut buf = [0; 8192];
        while let Ok(n @ 1..) = err.read(&mut buf).await {
            let mut log = log.lock().unwrap();
            log.extend_from_slice(&buf[..n]);
            let extra = log.len().saturating_sub(4096);
            log.drain(..extra);
            drop(log);
            let c = Arc::new(buf[..n].to_vec());
            let m = act(move |r| {
                if let Some(g) = r.groups.get(&gid) {
                    g.stderr(c);
                }
            });
            _ = ev.try_send(m);
        }
    });
    let reader = async {
        loop {
            let msg = lsp::read_frame(&mut input).await?;
            if msg["id"] == "mux/shutdown" && msg.get("method").is_none() {
                return Ok(());
            }
            let m = act(move |r| {
                if r.groups.get_mut(&gid).is_some_and(|g| g.server(msg)) {
                    r.notify_executable_mismatches(gid);
                }
            });
            _ = tx.send(m).await;
        }
    };
    let writer = async {
        while let Some((data, _)) = rx.recv().await {
            write(&mut out, &[], &data, IO_LIMIT).await?;
        }
        let stop = br#"{"jsonrpc":"2.0","id":"mux/shutdown","method":"shutdown","params":null}"#;
        write(&mut out, &[], stop, GRACE).await?;
        tokio::time::sleep(GRACE).await;
        Ok(())
    };
    let res: Result<()> = tokio::select! { r = reader => r, r = writer => r };
    drop(rx);
    let exit = br#"{"jsonrpc":"2.0","method":"exit"}"#;
    let why = match res {
        Ok(()) => {
            _ = write(&mut out, &[], exit, GRACE).await;
            "language server shut down".into()
        }
        Err(e) => e.to_string(),
    };
    drop(out);
    _ = tokio::time::timeout(Duration::from_millis(50), &mut errors).await;
    errors.abort();
    let log = String::from_utf8_lossy(&tail.lock().unwrap()).into_owned();
    let stop = act(move |r| {
        // Before initialization the only explanation is on standard error.
        let early = r.groups.get(&gid).filter(|g| g.result.is_none());
        let why = match early {
            None => why,
            Some(g) => match (&g.failure, log.trim()) {
                (Some(failure), _) => failure.clone(),
                (None, "") => g.failed(&why),
                (None, log) => g.failed(log),
            },
        };
        r.remove_group(gid, &why);
    });
    _ = tx.send(stop).await;
    if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
        child.kill_tree();
        _ = child.wait().await;
    }
}
