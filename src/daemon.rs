//! A background process per repository that keeps language servers warm.
use crate::lsp::{location, position};
use crate::registry::Registry;
use crate::server::{Failure, Server};
use crate::{Result, VERSION};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const IDLE: u64 = 900;
const WAIT: u64 = 100;
const GROWTH: u64 = 256 << 20;

pub fn seconds(name: &str, default: u64) -> Duration {
    let value = env::var(name).ok().and_then(|v| v.parse().ok());
    Duration::from_secs(value.unwrap_or(default))
}

fn private_dir() -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let user = rustix::process::geteuid().as_raw();
        let dir = env::temp_dir().join(format!("st-{user}"));
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.uid() == user && meta.mode() & 0o077 == 0,
            "{} must be a private directory",
            dir.display()
        );
        Ok(dir)
    }
    #[cfg(not(unix))]
    {
        let dir = env::temp_dir().join("st");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

// Another build gets another daemon, so a rebuilt binary is never answered by
// an old process.
fn endpoint(root: &Path) -> Result<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let exe = env::current_exe()?.metadata()?;
    let mut hash = DefaultHasher::new();
    (root, VERSION, exe.len(), exe.modified()?).hash(&mut hash);
    Ok(private_dir()?.join(format!("{:016x}", hash.finish())))
}

// A socket file in the private directory. Sandboxes that cut the network off
// usually leave these alone.
#[cfg(unix)]
mod link {
    use crate::Result;
    use std::io::{self, BufReader};
    use std::os::unix::net::UnixListener;
    use std::path::Path;

    pub type Stream = std::os::unix::net::UnixStream;

    pub fn connect(path: &Path) -> Option<BufReader<Stream>> {
        Some(BufReader::new(Stream::connect(path).ok()?))
    }

    /// Only the holder of the lock may call this.
    pub fn listen(
        path: &Path,
    ) -> Result<impl FnMut() -> io::Result<BufReader<Stream>> + Send + use<>> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        Ok(move || Ok(BufReader::new(listener.accept()?.0)))
    }
}

// Elsewhere, a local port and a file with a secret only the user can read.
#[cfg(not(unix))]
mod link {
    use crate::Result;
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::Path;
    use std::time::Duration;

    pub type Stream = std::net::TcpStream;

    pub fn connect(path: &Path) -> Option<BufReader<Stream>> {
        let text = std::fs::read_to_string(path).ok()?;
        let (port, token) = text.split_once(' ')?;
        let address = (Ipv4Addr::LOCALHOST, port.parse().ok()?).into();
        let mut stream = Stream::connect_timeout(&address, Duration::from_secs(2)).ok()?;
        stream.set_nodelay(true).ok()?;
        writeln!(stream, "{token}").ok()?;
        Some(BufReader::new(stream))
    }

    pub fn listen(
        path: &Path,
    ) -> Result<impl FnMut() -> io::Result<BufReader<Stream>> + Send + use<>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let mut secret = [0; 16];
        getrandom::fill(&mut secret).map_err(|e| e.to_string())?;
        let token: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, format!("{} {token}", listener.local_addr()?.port()))?;
        std::fs::rename(&temp, path)?;
        Ok(move || {
            let (stream, _) = listener.accept()?;
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line)?;
            if line.trim() != token {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            stream.get_mut().set_read_timeout(None)?;
            Ok(stream)
        })
    }
}
use link::{Stream, connect};

/// Files with zero-based lines.
pub type Places = Vec<(PathBuf, usize)>;

/// A connection to the repository's daemon, started on first use.
pub struct Client {
    root: PathBuf,
    stream: Option<BufReader<Stream>>,
    deadline: Instant,
}

impl Client {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            stream: None,
            deadline: Instant::now() + seconds("ST_TIMEOUT", WAIT),
        }
    }

    fn stream(&mut self, start: bool) -> Result<Option<&mut BufReader<Stream>>> {
        if self.stream.is_none() {
            let path = endpoint(&self.root)?;
            self.stream = connect(&path);
            if self.stream.is_none() && start {
                let spawn = || -> Result<()> {
                    let mut command = Command::new(env::current_exe()?);
                    command
                        .arg("--daemon")
                        .arg(&self.root)
                        .current_dir(&self.root)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    #[cfg(unix)]
                    std::os::unix::process::CommandExt::process_group(&mut command, 0);
                    #[cfg(windows)]
                    std::os::windows::process::CommandExt::creation_flags(
                        &mut command,
                        0x0800_0208,
                    );
                    command.spawn()?;
                    Ok(())
                };
                let until = Instant::now() + Duration::from_secs(10);
                let mut tries = 0;
                while self.stream.is_none() {
                    // Start again if the first one lost a race with an exiting daemon.
                    if tries % 100 == 0 {
                        spawn()?;
                    }
                    tries += 1;
                    ensure!(
                        Instant::now() < until,
                        "cannot start the background process"
                    );
                    thread::sleep(Duration::from_millis(20));
                    self.stream = connect(&path);
                }
            }
        }
        Ok(self.stream.as_mut())
    }

    fn exchange(&mut self, call: &Value, start: bool) -> Result<Option<Value>> {
        for attempt in 0..2 {
            let Some(stream) = self.stream(start)? else {
                return Ok(None);
            };
            let mut line = String::new();
            let sent =
                writeln!(stream.get_mut(), "{call}").and_then(|()| stream.read_line(&mut line));
            if sent.is_ok_and(|n| n > 0) {
                return Ok(Some(serde_json::from_str(&line)?));
            }
            self.stream = None;
            ensure!(attempt == 0, "the background process stopped");
        }
        Ok(None)
    }

    fn call(&mut self, mut call: Value) -> Result<Value> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if call.get("ms").is_none() {
            call["ms"] = json!(left.as_millis() as u64);
        }
        let mut reply = self.exchange(&call, true)?.ok_or("no background process")?;
        if let Some(what) = reply["busy"].as_str() {
            return Err(format!(
                "not ready yet: {what}. It continues in the background, so run the same command again (ST_TIMEOUT sets a longer wait in seconds)"
            )
            .into());
        }
        if let Some(error) = reply["error"].as_str() {
            return Err(error.into());
        }
        Ok(reply["ok"].take())
    }

    /// One request about a file or a zero-based line and byte column.
    pub fn ask(
        &mut self,
        file: &Path,
        at: Option<(usize, usize)>,
        method: &str,
        extra: Value,
    ) -> Result<(Value, crate::lsp::Encoding)> {
        let mut reply =
            self.call(json!({"op":"ask","file":file,"at":at,"method":method,"extra":extra}))?;
        let encoding = reply["encoding"].as_str().unwrap_or_default();
        let encoding = crate::lsp::Encoding::parse(encoding);
        Ok((reply["data"].take(), encoding))
    }

    /// Where each position is declared. None where there was no time to ask.
    pub fn definitions(
        &mut self,
        sites: &[(PathBuf, usize, usize)],
        limit: Duration,
    ) -> Result<Vec<Option<Places>>> {
        let call = json!({"op":"definitions","sites":sites,"ms":limit.as_millis() as u64});
        let reply = self.call(call)?;
        Ok(places(&reply))
    }

    pub fn diagnostics(&mut self, files: &[PathBuf], own: usize) -> Result<Value> {
        self.call(json!({"op":"diagnostics","files":files,"own":own}))
    }

    pub fn control(&mut self, op: &str) -> Result<Option<Value>> {
        Ok(self
            .exchange(&json!({"op":op}), false)?
            .map(|mut r| r["ok"].take()))
    }
}

fn places(reply: &Value) -> Vec<Option<Vec<(PathBuf, usize)>>> {
    let row = |r: &Value| Some((PathBuf::from(r[0].as_str()?), r[1].as_u64()? as usize));
    crate::lsp::items(reply)
        .iter()
        .map(|list| Some(list.as_array()?.iter().filter_map(row).collect()))
        .collect()
}

struct Daemon {
    root: PathBuf,
    registry: Registry,
    servers: Mutex<HashMap<(String, PathBuf), Arc<Server>>>,
    active: AtomicUsize,
    used: Mutex<Instant>,
}

impl Daemon {
    fn server(&self, file: &Path) -> Result<Arc<Server>> {
        let place = self.registry.resolve(file, &self.root)?;
        let key = (place.spec.name.clone(), place.root.clone());
        let mut servers = self.servers.lock().unwrap();
        if let Some(server) = servers.get(&key) {
            if server.alive() {
                return Ok(server.clone());
            }
            // It worked before or its problem was reported. Start over.
            servers.remove(&key);
        }
        let server = Arc::new(Server::start(place)?);
        servers.insert(key, server.clone());
        Ok(server)
    }

    /// A server that has seen every edit on disk.
    fn synced(&self, file: &Path, deadline: Instant) -> std::result::Result<Arc<Server>, Failure> {
        let mut server = self.server(file)?;
        let began = server.running();
        if let Err(e) = server.ready(deadline) {
            // Someone killed a server that had been working.
            if !began || server.alive() {
                return Err(e);
            }
            server = self.server(file)?;
            server.ready(deadline)?;
        }
        server.sync();
        Ok(server)
    }

    fn run(self: &Arc<Self>, call: &Value) -> std::result::Result<Value, Failure> {
        let limit = Duration::from_millis(call["ms"].as_u64().unwrap_or(0));
        let deadline = Instant::now() + limit;
        let file = || {
            call["file"]
                .as_str()
                .map(PathBuf::from)
                .ok_or("missing file")
        };
        let fail = |e: &str| Failure::Failed(e.to_owned());
        match call["op"].as_str().unwrap_or_default() {
            "ask" => {
                let file = file().map_err(fail)?;
                let server = self.synced(&file, deadline)?;
                let at = call["at"][0].as_u64().zip(call["at"][1].as_u64());
                let at = at.map(|(line, byte)| (line as usize, byte as usize));
                let method = call["method"].as_str().unwrap_or_default();
                let data = server.ask(&file, at, method, &call["extra"], deadline)?;
                Ok(json!({"data":data,"encoding":server.encoding().name()}))
            }
            "definitions" => {
                let sites = crate::lsp::items(&call["sites"]);
                if let Some(file) = sites.first().and_then(|s| s[0].as_str()) {
                    self.synced(Path::new(file), deadline)?;
                }
                let next = AtomicUsize::new(0);
                let out = Mutex::new(vec![Value::Null; sites.len()]);
                thread::scope(|scope| {
                    for _ in 0..8.min(sites.len()) {
                        scope.spawn(|| {
                            while let Some((i, site)) = {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                sites.get(i).map(|s| (i, s))
                            } {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                if let Some(rows) = self.definition(site, deadline) {
                                    out.lock().unwrap()[i] = rows;
                                }
                            }
                        });
                    }
                });
                Ok(Value::Array(out.into_inner().unwrap()))
            }
            "diagnostics" => {
                let mut out = json!({});
                if let Some(file) = call["files"][0].as_str() {
                    // A missing server is reported per file below.
                    if let Err(Failure::Busy(what)) = self.synced(Path::new(file), deadline) {
                        return Err(Failure::Busy(what));
                    }
                }
                let mut groups = vec![];
                let own = call["own"].as_u64().unwrap_or(0) as usize;
                for (i, name) in crate::lsp::items(&call["files"]).iter().enumerate() {
                    let name = name.as_str().unwrap_or_default();
                    let path = Path::new(name);
                    match self.server(path) {
                        Err(why) => out[name] = json!({"error":why.to_string()}),
                        Ok(server) => {
                            let same = |g: &&mut (Arc<Server>, Vec<&Path>, usize)| {
                                Arc::ptr_eq(&g.0, &server)
                            };
                            match groups.iter_mut().find(same) {
                                Some(group) => {
                                    group.1.push(path);
                                    group.2 += usize::from(i < own);
                                }
                                None => groups.push((server, vec![path], usize::from(i < own))),
                            }
                        }
                    }
                }
                for (server, paths, own) in groups {
                    let encoding = server.encoding().name();
                    let reports = server.diagnostics(&paths, own, deadline);
                    for (path, report) in paths.iter().zip(reports) {
                        out[path.to_string_lossy().as_ref()] = match report {
                            Ok(rows) => json!({"rows":rows,"encoding":encoding}),
                            Err(Failure::Busy(_)) => json!({"late":true}),
                            Err(Failure::Failed(why)) => json!({"error":why}),
                        };
                    }
                }
                Ok(out)
            }
            "status" => {
                let servers = self.servers.lock().unwrap();
                Ok(servers.values().map(|s| s.status()).collect())
            }
            op => Err(Failure::Failed(format!("unknown request {op}"))),
        }
    }

    fn definition(&self, site: &Value, deadline: Instant) -> Option<Value> {
        let file = Path::new(site[0].as_str()?);
        let at = (site[1].as_u64()? as usize, site[2].as_u64()? as usize);
        let server = self.server(file).ok()?;
        let extra = Value::Null;
        let data = server.ask(file, Some(at), "textDocument/definition", &extra, deadline);
        let data = data.ok()?;
        let rows = match &data {
            Value::Array(rows) => rows.as_slice(),
            Value::Object(_) => std::slice::from_ref(&data),
            _ => &[],
        };
        rows.iter()
            .map(|row| {
                let (path, range) = location(row)?;
                Some(json!([path, position(&range["start"])?.0]))
            })
            .collect()
    }

    fn session(self: &Arc<Self>, mut stream: BufReader<Stream>) -> Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            if stream.read_line(&mut line)? == 0 {
                return Ok(());
            }
            let call: Value = serde_json::from_str(&line)?;
            if call["op"] == "stop" {
                // Remove the endpoint first, so nobody connects to a process on its way out.
                let _ = fs::remove_file(endpoint(&self.root)?);
                self.servers.lock().unwrap().values().for_each(|s| s.stop());
                writeln!(stream.get_mut(), "{}", json!({"ok":true}))?;
                std::process::exit(0);
            }
            self.active.fetch_add(1, Ordering::SeqCst);
            let reply = match self.run(&call) {
                Ok(value) => json!({"ok":value}),
                Err(Failure::Busy(what)) => json!({"busy":what}),
                Err(Failure::Failed(why)) => json!({"error":why}),
            };
            *self.used.lock().unwrap() = Instant::now();
            self.active.fetch_sub(1, Ordering::SeqCst);
            writeln!(stream.get_mut(), "{reply}")?;
        }
    }
}

pub fn serve(root: &Path) -> Result<()> {
    let path = endpoint(root)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let daemon = Arc::new(Daemon {
        root: root.to_owned(),
        registry: Registry::load()?,
        servers: Mutex::default(),
        active: AtomicUsize::new(0),
        used: Mutex::new(Instant::now()),
    });
    let mut accept = link::listen(&path)?;
    let shared = daemon.clone();
    thread::spawn(move || {
        loop {
            match accept() {
                Ok(stream) => {
                    let daemon = shared.clone();
                    thread::spawn(move || _ = daemon.session(stream));
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    let idle = seconds("ST_IDLE", IDLE);
    let mut rest = 0;
    loop {
        thread::sleep(Duration::from_millis(250).min(idle));
        if daemon.active.load(Ordering::SeqCst) > 0 {
            rest = 0;
            continue;
        }
        if daemon.used.lock().unwrap().elapsed() >= idle || !root.is_dir() {
            break;
        }
        // Loaded servers can hold gigabytes. When another program, such as a
        // build, starts to need that memory, it matters more.
        if let Some(memory) = crate::memory::read() {
            rest = memory.free.max(rest);
            if memory.short() && rest - memory.free > GROWTH {
                let mut servers = daemon.servers.lock().unwrap();
                servers.retain(|_, server| Arc::strong_count(server) > 1);
                rest = 0;
            }
        }
    }
    let _ = fs::remove_file(&path);
    daemon.servers.lock().unwrap().clear();
    Ok(())
}
