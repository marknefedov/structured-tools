//! One authenticated endpoint per project. A length-prefixed command after
//! the handshake distinguishes editor connections from MCP (empty command).
use crate::{Result, VERSION, lsp::MAX_FRAME_BYTES, mux::Pool, registry::Registry, tools};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, thread};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const HELLO: Duration = Duration::from_secs(2);
const MAX_CLIENTS: usize = 64;

fn fill_random(buf: &mut [u8]) -> Result<()> {
    #[cfg(unix)]
    {
        File::open("/dev/urandom")?.read_exact(buf)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                algorithm: *mut std::ffi::c_void,
                buffer: *mut u8,
                length: u32,
                flags: u32,
            ) -> i32;
        }
        let status =
            unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, 2) };
        ensure!(status == 0, "BCryptGenRandom failed: {status:#x}");
        Ok(())
    }
}

fn endpoint(root: &Path) -> Result<PathBuf> {
    #[cfg(unix)]
    let uid = unsafe { libc::geteuid() };
    #[cfg(unix)]
    let dir = env::temp_dir().join(format!("structured-tools-{uid}"));
    #[cfg(not(unix))]
    let dir = env::temp_dir().join("structured-tools");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        builder.mode(0o700);
        builder.recursive(true).create(&dir)?;
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
            "expected a private directory owned by the current user at {}",
            dir.display()
        );
    }
    #[cfg(not(unix))]
    builder.recursive(true).create(&dir)?;
    let mut hash = DefaultHasher::new();
    (root, VERSION, 5).hash(&mut hash);
    Ok(dir.join(format!("{:016x}.addr", hash.finish())))
}

fn connect(path: &Path) -> Result<TcpStream> {
    let record = fs::read(path)?;
    ensure!(record.len() == 34, "incomplete endpoint");
    let port = u16::from_be_bytes([record[0], record[1]]);
    let mut conn = TcpStream::connect_timeout(&(LOCAL, port).into(), HELLO)?;
    conn.set_nodelay(true)?;
    conn.set_read_timeout(Some(HELLO))?;
    conn.set_write_timeout(Some(HELLO))?;
    let mut proof = [0; 16];
    conn.read_exact(&mut proof)?;
    ensure!(proof == record[2..18], "wrong broker");
    conn.write_all(&record[18..])?;
    conn.set_read_timeout(Some(Duration::from_secs(180)))?;
    conn.set_write_timeout(Some(Duration::from_secs(30)))?;
    Ok(conn)
}

fn start(root: &Path, path: &Path) -> Result<TcpStream> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env(crate::lsp::INTERNAL_BROKER_ENV, "1")
        .arg("--broker")
        .arg("--root")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000208); // CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let lock = path.with_extension("lock");
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        thread::sleep(Duration::from_millis(40));
        match connect(path) {
            Ok(conn) => {
                drop(child.stderr.take());
                thread::spawn(move || child.wait());
                return Ok(conn);
            }
            Err(err) if Instant::now() >= deadline => {
                return Err(err.context("could not connect to project broker"));
            }
            Err(_) => (),
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let mut detail = String::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr.take(4096).read_to_string(&mut detail);
                }
                let detail = detail.trim();
                if detail.is_empty() {
                    return Err(format!("broker startup failed: {status}").into());
                }
                return Err(detail
                    .strip_prefix("error: ")
                    .unwrap_or(detail)
                    .to_owned()
                    .into());
            }
            if !lock.exists() || claim(&lock, false).is_some() {
                child = cmd.spawn()?;
            }
        }
    }
}

pub fn socket(root: &Path, command: &[OsString]) -> Result<TcpStream> {
    let path = endpoint(root)?;
    sweep(path.parent().unwrap());
    let mut socket = connect(&path).or_else(|_| start(root, &path))?;
    let header = serde_json::to_vec(command)?;
    ensure!(header.len() <= 65536, "command exceeds 64 KiB");
    socket.write_all(&(header.len() as u32).to_be_bytes())?;
    socket.write_all(&header)?;
    Ok(socket)
}

pub struct Client {
    root: PathBuf,
    socket: BufReader<TcpStream>,
}

impl Client {
    pub fn open(root: PathBuf) -> Result<Self> {
        let socket = socket(&root, &[])?;
        Ok(Self {
            root,
            socket: BufReader::new(socket),
        })
    }

    /// Perform an RPC call against this project broker, reconnecting and retrying
    /// once on transport disconnect when the tool is read-only or `dry_run: true`.
    /// Also returns `Err` when a disconnect occurs without retrying mutations.
    pub fn call_or_reconnect(&mut self, params: &Value) -> Result<(Value, bool)> {
        match self.call_existing(params) {
            Ok(out) => Ok(out),
            Err(err) => {
                let name = params["name"].as_str().unwrap_or_default();
                let safe_retry = !tools::mutating(name) || tools::is_dry_run(params);
                if !safe_retry {
                    return Err(err.context("outcome unknown, check state before retrying"));
                }
                *self = Self::open(self.root.clone())?;
                self.call_existing(params)
            }
        }
    }

    /// Perform an RPC call using the existing broker socket without reconnecting or spawning.
    pub fn call_existing(&mut self, params: &Value) -> Result<(Value, bool)> {
        let reply = self.exchange_transport(params)?;
        if let Some(message) = reply["error"].as_str() {
            Ok((Value::String(message.to_owned()), true))
        } else {
            Ok((reply["result"].clone(), false))
        }
    }

    fn exchange_transport(&mut self, params: &Value) -> Result<Value> {
        let payload = format!("{params}\n");
        self.socket.get_mut().write_all(payload.as_bytes())?;
        let mut line = String::new();
        (&mut self.socket)
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_line(&mut line)?;
        ensure!(line.len() <= MAX_FRAME_BYTES, "broker reply exceeds 16 MiB");
        ensure!(line.ends_with('\n'), "broker disconnected");
        Ok(serde_json::from_str(&line)?)
    }
}

fn claim(path: &Path, create: bool) -> Option<File> {
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(4); // FILE_SHARE_DELETE only: no concurrent openers.
    }
    let file = options.create(create).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata().ok()?.nlink() == 0 {
            return None;
        }
    }
    Some(file)
}

fn cleanup(path: &Path) {
    for ext in ["addr", "tmp", "lock"] {
        let _ = fs::remove_file(path.with_extension(ext));
    }
}

fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "lock")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && let Some(_lease) = claim(&path, false)
        {
            cleanup(&path);
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn serve(root: PathBuf) -> Result<()> {
    let path = endpoint(&root)?;
    let Some(_lease) = claim(&path.with_extension("lock"), true) else {
        return Ok(());
    };
    let result = match Registry::load(&root) {
        Ok(registry) => listen(root, &path, registry).await,
        Err(err) => Err(err),
    };
    cleanup(&path);
    result
}

async fn listen(root: PathBuf, path: &Path, registry: Registry) -> Result<()> {
    let listener = TcpListener::bind((LOCAL, 0)).await?;
    let mut record = [0; 34];
    record[..2].copy_from_slice(&listener.local_addr()?.port().to_be_bytes());
    fill_random(&mut record[2..])?;
    let staging = path.with_extension("tmp");
    fs::write(&staging, record)?;
    fs::rename(staging, path)?;

    let hub = crate::mux::Hub::new(root.clone(), registry);
    let pool = Pool::new(root, hub.handle());
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            incoming = listener.accept(), if clients.len() < MAX_CLIENTS => {
                match incoming {
                    Ok((stream, _)) => {
                        clients.spawn(session(stream, pool.clone(), record));
                    }
                    Err(err) => {
                        eprintln!("broker accept error: {err}");
                        sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {
                if clients.is_empty() { break; }
            }
            // Only for a launcher that died before making its first connection.
            _ = sleep(Duration::from_secs(5)), if clients.is_empty() => break,
        }
    }
    let _ = fs::remove_file(path);
    drop(listener);
    hub.shutdown().await;
    Ok(())
}

async fn session(mut conn: tokio::net::TcpStream, pool: Pool, record: [u8; 34]) -> Result<()> {
    conn.set_nodelay(true)?;
    let header = timeout(HELLO, async {
        conn.write_all(&record[2..18]).await?;
        let mut proof = [0; 16];
        conn.read_exact(&mut proof).await?;
        ensure!(proof == record[18..], "unauthorized");
        let size = conn.read_u32().await? as usize;
        ensure!(size <= 65536, "oversized command");
        let mut header = vec![0; size];
        conn.read_exact(&mut header).await?;
        Ok::<_, crate::Error>(header)
    })
    .await??;
    let command: Vec<OsString> = serde_json::from_slice(&header)?;
    if let Some(program) = command.first() {
        ensure!(
            Path::new(program).is_absolute(),
            "expected absolute server executable"
        );
        return pool.hub.clone().session(conn, command).await;
    }
    let mut stream = tokio::io::BufReader::new(conn);
    loop {
        let mut line = String::new();
        if (&mut stream)
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_line(&mut line)
            .await?
            == 0
        {
            return Ok(());
        }
        ensure!(
            line.len() <= MAX_FRAME_BYTES && line.ends_with('\n'),
            "invalid call"
        );
        let call = serde_json::from_str(&line)?;
        let reply = tokio::select! {
            _ = stream.fill_buf() => return Ok(()),
            result = tools::run(&pool, call) => match result {
                Ok(data) => json!({"result": data}),
                Err(err) => json!({"error": err.to_string()}),
            }
        };
        timeout(
            Duration::from_secs(15),
            stream.write_all(format!("{reply}\n").as_bytes()),
        )
        .await??;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener as StdTcpListener;

    #[test]
    fn connect_sets_post_handshake_timeouts() {
        let listener = StdTcpListener::bind((LOCAL, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut record = [0u8; 34];
        record[..2].copy_from_slice(&port.to_be_bytes());
        for (i, b) in record[2..].iter_mut().enumerate() {
            *b = (i as u8).wrapping_add(1);
        }

        let endpoint_path = env::temp_dir().join(format!(
            "structured-tools-connect-test-{}.addr",
            std::process::id()
        ));
        fs::write(&endpoint_path, record).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&record[2..18]).unwrap();
            let mut client_proof = [0u8; 16];
            stream.read_exact(&mut client_proof).unwrap();
            assert_eq!(client_proof, record[18..]);
        });

        let conn = connect(&endpoint_path).unwrap();
        let _ = fs::remove_file(&endpoint_path);
        server.join().unwrap();

        assert_eq!(conn.read_timeout().unwrap(), Some(Duration::from_secs(180)));
        assert_eq!(conn.write_timeout().unwrap(), Some(Duration::from_secs(30)));
    }
}
