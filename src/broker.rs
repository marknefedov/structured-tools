use crate::lsp::{INTERNAL_BROKER_ENV, MAX_FRAME_BYTES};
use crate::{Result, VERSION, mux::Pool, registry::Registry, tools};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, ffi::OsString, fs, net::TcpStream, thread};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

const LOCAL: std::net::Ipv4Addr = std::net::Ipv4Addr::LOCALHOST;
pub const MAX_KEEP_WARM: u64 = 3600;
const HELLO: Duration = Duration::from_secs(2);
const MAX_LINE: u64 = MAX_FRAME_BYTES as u64 + 1;
pub fn private_dir() -> Result<PathBuf> {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let uid = rustix::process::geteuid().as_raw();
        let d = env::temp_dir().join(format!("structured-tools-{uid}"));
        let mut b = fs::DirBuilder::new();
        b.mode(0o700).recursive(true).create(&d)?;
        let (m, disp) = (d.symlink_metadata()?, d.display());
        let ok = m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0;
        ensure!(ok, "expected private dir owned by current user at {disp}");
        d
    };
    #[cfg(not(unix))]
    let dir = env::temp_dir().join("structured-tools");
    #[cfg(not(unix))]
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
fn endpoint(root: &Path) -> Result<PathBuf> {
    let dir = private_dir()?;
    let mut h = std::hash::DefaultHasher::new();
    // Older brokers would silently ignore audit requests.
    std::hash::Hash::hash(&(root, VERSION, 13), &mut h);
    Ok(dir.join(format!("{:016x}.addr", std::hash::Hasher::finish(&h))))
}
fn connect(path: &Path) -> Result<TcpStream> {
    let rec = fs::read(path)?;
    ensure!(rec.len() == 34, "incomplete endpoint");
    let port = u16::from_be_bytes([rec[0], rec[1]]);
    let mut c = TcpStream::connect_timeout(&(LOCAL, port).into(), HELLO)?;
    let (mut proof, secs) = ([0; 16], Duration::from_secs);
    c.set_nodelay(true)?;
    c.set_read_timeout(Some(HELLO))?;
    c.set_write_timeout(Some(HELLO))?;
    c.read_exact(&mut proof)?;
    ensure!(proof == rec[2..18], "wrong broker");
    c.write_all(&rec[18..])?;
    // Leave room for a slow request, its retries and the audit after it.
    let wait = crate::mux::request_limit() + secs(80);
    c.set_read_timeout(Some(wait.max(secs(180))))?;
    c.set_write_timeout(Some(secs(30)))?;
    Ok(c)
}
struct ChildGuard(Option<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = (c.kill(), c.wait());
        }
    }
}
#[cfg(unix)]
fn reap(child: Option<Child>) {
    static LIST: std::sync::Mutex<Vec<Child>> = std::sync::Mutex::new(Vec::new());
    if let Ok(mut list) = LIST.lock() {
        if let Some(mut c) = child {
            c.stderr = None;
            list.push(c);
        }
        list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
    }
}
#[cfg(not(unix))]
fn reap(_: Option<Child>) {}
fn start(root: &Path, path: &Path) -> Result<TcpStream> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env(INTERNAL_BROKER_ENV, "1").arg("--broker").arg(root);
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    cmd.stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x00000208);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let (lock, mut guard) = (path.with_extension("lock"), ChildGuard(Some(cmd.spawn()?)));
    let deadline = Instant::now() + Duration::from_secs(8);
    let timeout_msg = "could not connect to project broker";
    loop {
        thread::sleep(Duration::from_millis(40));
        match connect(path) {
            Ok(conn) => {
                reap(guard.0.take());
                return Ok(conn);
            }
            Err(e) if Instant::now() >= deadline => return Err(e.context(timeout_msg)),
            Err(_) => {}
        }
        if let Some(st) = guard.0.as_mut().map(Child::try_wait).transpose()?.flatten() {
            let mut c = guard.0.take().unwrap();
            let _ = c.wait();
            if !st.success() {
                let mut err = String::new();
                if let Some(s) = c.stderr.take() {
                    let _ = s.take(4096).read_to_string(&mut err);
                }
                let msg = err.trim();
                ensure!(!msg.is_empty(), "broker startup failed: {st}");
                return Err(msg.strip_prefix("error: ").unwrap_or(msg).into());
            }
        }
        if guard.0.is_none() && (!lock.exists() || claim(&lock, false).is_some()) {
            guard.0 = Some(cmd.spawn()?);
        }
    }
}
pub fn socket(root: &Path, command: &[OsString]) -> Result<TcpStream> {
    reap(None);
    let path = endpoint(root)?;
    let hex = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Ok(rd) = fs::read_dir(path.parent().unwrap()) {
        for p in rd.flatten().map(|e| e.path()) {
            let ok = p.extension() == Some("lock".as_ref())
                && p.file_stem().and_then(|s| s.to_str()).is_some_and(hex);
            if ok && let Some(lease) = claim(&p, false) {
                cleanup(&p, lease);
            }
        }
    }
    let mut sock = connect(&path).or_else(|_| start(root, &path))?;
    let hdr = serde_json::to_vec(command)?;
    ensure!(hdr.len() <= 65536, "command exceeds 64 KiB");
    sock.write_all(&(hdr.len() as u32).to_be_bytes())?;
    sock.write_all(&hdr)?;
    Ok(sock)
}
pub struct Client(PathBuf, BufReader<TcpStream>);
impl Client {
    pub fn open(root: PathBuf) -> Result<Self> {
        Ok(Self(root.clone(), BufReader::new(socket(&root, &[])?)))
    }
    /// Reach a running broker without ever starting one.
    pub fn existing(root: &Path) -> Option<Self> {
        let mut sock = connect(&endpoint(root).ok()?).ok()?;
        let header = b"[]";
        sock.write_all(&(header.len() as u32).to_be_bytes()).ok()?;
        sock.write_all(header).ok()?;
        Some(Self(root.to_owned(), BufReader::new(sock)))
    }
    pub fn call_or_reconnect(&mut self, params: &Value) -> Result<(Value, bool)> {
        self.call_existing(params).or_else(|err| {
            let name = params["name"].as_str().unwrap_or_default();
            if tools::mutating(name) && !tools::is_dry_run(params) {
                return Err(err.context("outcome unknown, check state before retrying"));
            }
            *self = Self::open(self.0.clone())?;
            self.call_existing(params)
        })
    }
    pub fn call_existing(&mut self, params: &Value) -> Result<(Value, bool)> {
        writeln!(self.1.get_mut(), "{params}")?;
        let mut line = String::new();
        (&mut self.1).take(MAX_LINE).read_line(&mut line)?;
        ensure!(line.len() <= MAX_FRAME_BYTES, "broker reply exceeds 16 MiB");
        ensure!(line.ends_with('\n'), "broker disconnected");
        let reply: Value = serde_json::from_str(&line)?;
        let err = reply["error"].as_str();
        let ok = || (reply["result"].clone(), false);
        Ok(err.map_or_else(ok, |m| (Value::String(m.into()), true)))
    }
}
fn claim(path: &Path, create: bool) -> Option<fs::File> {
    let mut opts = fs::File::options();
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut opts, 0);
    let file = opts.create(create).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&file.metadata().ok()?) == 0 {
        return None;
    }
    Some(file)
}
fn cleanup(path: &Path, lease: fs::File) {
    let _ = fs::remove_file(path.with_extension("addr"));
    let _ = fs::remove_file(path.with_extension("tmp"));
    #[cfg(windows)]
    drop(lease);
    let _ = fs::remove_file(path.with_extension("lock"));
    #[cfg(not(windows))]
    drop(lease);
}
#[tokio::main(flavor = "current_thread")]
pub async fn serve(root: PathBuf) -> Result<()> {
    let path = endpoint(&root)?;
    let Some(lease) = claim(&path.with_extension("lock"), true) else {
        return Ok(());
    };
    let res: Result<()> = async {
        let reg = Registry::load(&root)?;
        let listener = tokio::net::TcpListener::bind((LOCAL, 0)).await?;
        let (mut rec, tmp) = ([0; 34], path.with_extension("tmp"));
        rec[..2].copy_from_slice(&listener.local_addr()?.port().to_be_bytes());
        getrandom::fill(&mut rec[2..]).map_err(|e| e.to_string())?;
        fs::write(&tmp, rec)?;
        fs::rename(tmp, &path)?;
        let hub = crate::mux::Hub::new(root.clone(), reg);
        let (pool, mut clients) = (Pool::new(root, hub.handle()), tokio::task::JoinSet::new());
        // Each authenticated agent can request a bounded grace period on
        // disconnect. A probe or editor cannot extend another agent's lease.
        let mut until = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut first = true;
        loop {
            tokio::select! {
                inc = listener.accept(), if clients.len() < 64 => match inc {
                    Ok((s, _)) => {
                        let pool = pool.clone();
                        clients.spawn(async move {
                            let mut grace = Duration::ZERO;
                            let _ = session(s, pool, rec, &mut grace).await;
                            tokio::time::Instant::now() + grace
                        });
                    }
                    Err(e) => { let _ = writeln!(std::io::stderr(), "broker accept error: {e}"); tokio::time::sleep(Duration::from_millis(50)).await; }
                },
                done = clients.join_next(), if !clients.is_empty() => {
                    let now = tokio::time::Instant::now();
                    let deadline = done.and_then(|r| r.ok()).unwrap_or(now);
                    until = if first { deadline } else { until.max(deadline) };
                    first = false;
                    if clients.is_empty() && until <= now { break; }
                },
                _ = tokio::time::sleep_until(until), if clients.is_empty() => break,
            }
        }
        let _ = fs::remove_file(&path);
        drop(listener);
        hub.shutdown().await;
        Ok(())
    }
    .await;
    cleanup(&path, lease);
    res
}
async fn session(
    mut conn: tokio::net::TcpStream,
    pool: Pool,
    rec: [u8; 34],
    grace: &mut Duration,
) -> Result<()> {
    conn.set_nodelay(true)?;
    let cmd: Vec<OsString> = tokio::time::timeout(HELLO, async {
        let mut proof = [0; 16];
        conn.write_all(&rec[2..18]).await?;
        conn.read_exact(&mut proof).await?;
        ensure!(proof == rec[18..], "unauthorized");
        let n = conn.read_u32().await? as usize;
        ensure!(n <= 65536, "oversized command");
        let mut hdr = vec![0; n];
        conn.read_exact(&mut hdr).await?;
        Ok::<_, crate::Error>(serde_json::from_slice(&hdr)?)
    })
    .await??;
    if let Some(prog) = cmd.first() {
        let abs = Path::new(prog).is_absolute();
        ensure!(abs, "expected absolute server executable");
        return pool.hub.clone().session(conn, cmd).await;
    }
    let (mut stream, mut line) = (tokio::io::BufReader::new(conn), String::new());
    while (&mut stream).take(MAX_LINE).read_line(&mut line).await? > 0 {
        let ok = line.len() <= MAX_FRAME_BYTES && line.ends_with('\n');
        ensure!(ok, "invalid call");
        let call: Value = serde_json::from_str(&line)?;
        let secs = call["keep_warm_secs"]
            .as_u64()
            .unwrap_or(0)
            .min(MAX_KEEP_WARM);
        line.clear();
        let reply = tokio::select! {
            _ = stream.fill_buf() => return Ok(()),
            res = tools::run(&pool, call) => res.map_or_else(|e| json!({"error": e.to_string()}), |d| json!({"result": d})),
        };
        // A timeout during indexing must not throw the index away.
        let busy = reply["error"] == crate::mux::INDEXING;
        if (busy || reply.get("result").is_some()) && secs > 0 {
            *grace = Duration::from_secs(secs);
        }
        let bytes = format!("{reply}\n");
        tokio::time::timeout(Duration::from_secs(15), stream.write_all(bytes.as_bytes())).await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connect_sets_post_handshake_timeouts() {
        let (l, mut rec) = (std::net::TcpListener::bind((LOCAL, 0)).unwrap(), [7u8; 34]);
        rec[..2].copy_from_slice(&l.local_addr().unwrap().port().to_be_bytes());
        let p = env::temp_dir().join(format!("st-conn-{}.addr", std::process::id()));
        fs::write(&p, rec).unwrap();
        let srv = thread::spawn(move || {
            let (mut s, mut b) = (l.accept().unwrap().0, [0u8; 16]);
            let (w, r) = (s.write_all(&rec[2..18]), s.read_exact(&mut b));
            assert!(w.is_ok() && r.is_ok() && b == rec[18..]);
        });
        let (c, _) = (connect(&p).unwrap(), fs::remove_file(&p));
        srv.join().unwrap();
        assert_eq!(c.read_timeout().unwrap(), Some(Duration::from_secs(180)));
        assert_eq!(c.write_timeout().unwrap(), Some(Duration::from_secs(30)));
    }
}
