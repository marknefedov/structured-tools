//! One broker per canonical project root. Only tool calls cross this boundary.
use crate::{VERSION, lsp::Pool, tools};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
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

fn endpoint(root: &Path) -> Result<PathBuf> {
    let dir = env::home_dir()
        .context("missing home directory")?
        .join(".structured-tools");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.recursive(true).create(&dir)?;
        ensure!(
            dir.metadata()?.permissions().mode() & 0o077 == 0,
            "set permissions on {} to 0700",
            dir.display()
        );
    }
    #[cfg(not(unix))]
    builder.recursive(true).create(&dir)?;
    let mut hash = DefaultHasher::new();
    (root, VERSION).hash(&mut hash);
    Ok(dir.join(format!("{:016x}.addr", hash.finish())))
}

// Check both halves before exchanging project data. A stale port may have
// been reassigned to an unrelated service since the broker exited.
fn connect(path: &Path) -> Result<TcpStream> {
    let record = fs::read(path)?;
    ensure!(record.len() == 34, "incomplete endpoint");
    let port = u16::from_be_bytes([record[0], record[1]]);
    let mut conn = TcpStream::connect_timeout(&(LOCAL, port).into(), HELLO)?;
    conn.set_read_timeout(Some(HELLO))?;
    conn.set_write_timeout(Some(HELLO))?;
    let mut proof = [0; 16];
    conn.read_exact(&mut proof)?;
    ensure!(proof == record[2..18], "wrong broker");
    conn.write_all(&record[18..])?;
    conn.set_read_timeout(Some(Duration::from_secs(180)))?;
    Ok(conn)
}

fn start(root: &Path, path: &Path) -> Result<TcpStream> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.arg("--broker")
        .arg("--root")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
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
    let mut child = cmd.spawn()?;
    thread::spawn(move || child.wait());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        thread::sleep(Duration::from_millis(40));
        match connect(path) {
            Ok(conn) => return Ok(conn),
            Err(err) if Instant::now() >= deadline => {
                return Err(err).context("could not connect to project broker");
            }
            Err(_) => continue,
        }
    }
}

pub fn call(root: &Path, params: &Value) -> Result<Value> {
    let path = endpoint(root)?;
    let mut conn = connect(&path).or_else(|_| start(root, &path))?;
    writeln!(conn, "{params}")?;
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line)?;
    let mut reply: Value = serde_json::from_str(&line).context("invalid broker reply")?;
    if let Some(message) = reply["error"].as_str() {
        bail!("{message}");
    }
    Ok(reply["result"].take())
}

#[tokio::main(flavor = "current_thread")]
pub async fn serve(root: PathBuf) -> Result<()> {
    let path = endpoint(&root)?;
    let lease = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    // A broker can be shutting down (no endpoint, lease still held) when
    // a new agent arrives. Wait for its children to exit before replacing it.
    let deadline = Instant::now() + Duration::from_secs(7);
    loop {
        match lease.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if !path.exists() && Instant::now() < deadline => {
                sleep(Duration::from_millis(50)).await;
            }
            Err(fs::TryLockError::WouldBlock) => return Ok(()),
            Err(err) => return Err(err.into()),
        }
    }
    let listener = TcpListener::bind((LOCAL, 0)).await?;
    let mut record = [0; 34];
    record[..2].copy_from_slice(&listener.local_addr()?.port().to_be_bytes());
    getrandom::fill(&mut record[2..]).map_err(|e| anyhow::anyhow!("{e}"))?;
    let staging = path.with_extension("tmp");
    fs::write(&staging, record)?;
    fs::rename(staging, &path)?;

    let idle = env::var("STRUCTURED_TOOLS_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(120u64)
        .max(1);
    let pool = Pool::new(root);
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            incoming = listener.accept(), if clients.len() < crate::MAX_CLIENTS => {
                let (conn, _) = incoming?;
                let pool = pool.clone();
                clients.spawn(async move {
                    let mut stream = tokio::io::BufReader::new(conn);
                    let mut line = String::new();
                    timeout(HELLO, async {
                        stream.write_all(&record[2..18]).await?;
                        let mut proof = [0;16];
                        stream.read_exact(&mut proof).await?;
                        ensure!(proof == record[18..], "unauthorized");
                        (&mut stream).take(65536).read_line(&mut line).await?;
                        ensure!(line.ends_with('\n'), "invalid call");
                        Ok::<_,anyhow::Error>(())
                    }).await??;
                    let reply = match tools::run(&pool,serde_json::from_str(&line)?).await {
                        Ok(data) => json!({"result":data}),
                        Err(err) => json!({"error":format!("{err:#}")}),
                    };
                    timeout(Duration::from_secs(15),stream.write_all(format!("{reply}\n").as_bytes())).await??;
                    Ok::<_,anyhow::Error>(())
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => (),
            _ = sleep(Duration::from_secs(idle)), if clients.is_empty() => break,
        }
    }
    let _ = fs::remove_file(path);
    drop(listener);
    pool.shutdown().await;
    Ok(())
}
