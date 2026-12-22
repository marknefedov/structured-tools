//! A background process per repository that keeps language servers warm.
use crate::lsp::{location, position};
use crate::registry::Registry;
use crate::server::{Failure, Server};
use crate::{Result, VERSION};
use serde_json::{Value, json};
use std::collections::HashMap;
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

// Clients and the daemon talk through files in the private directory: ID.req,
// then ID.res. Agent sandboxes often block every kind of socket, but a program
// that cannot write to its temporary directory could do little anyway.
fn spool(endpoint: &Path) -> PathBuf {
    endpoint.with_extension("d")
}

fn put(path: &Path, value: &Value) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, value.to_string())?;
    fs::rename(&temp, path)?;
    Ok(())
}

fn lock(endpoint: &Path) -> Result<fs::File> {
    let mut options = fs::File::options();
    let options = options.create(true).truncate(false).write(true);
    Ok(options.open(endpoint.with_extension("lock"))?)
}

/// Windows gives a new process every handle that may be inherited. The daemon
/// would hold the pipes of the program that called us, which then waits for the
/// daemon to end.
#[cfg(windows)]
#[allow(unsafe_code)]
fn keep_own_pipes() {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    unsafe extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }
    const INHERIT: u32 = 1;
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: the standard handles stay open for the life of the process,
        // and a missing or invalid one only makes the call fail.
        unsafe { SetHandleInformation(handle, INHERIT, 0) };
    }
}

/// Files with zero-based lines.
pub type Places = Vec<(PathBuf, usize)>;

/// Talks to the repository's daemon and starts it on first use.
pub struct Client {
    root: PathBuf,
    deadline: Instant,
}

impl Client {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            deadline: Instant::now() + seconds("ST_TIMEOUT", WAIT),
        }
    }

    fn spawn(&self) -> Result<()> {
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
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0208);
        #[cfg(windows)]
        keep_own_pipes();
        command.spawn()?;
        Ok(())
    }

    fn exchange(&mut self, call: &Value, start: bool) -> Result<Option<Value>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let endpoint = endpoint(&self.root)?;
        let lock = lock(&endpoint)?;
        // The daemon holds the lock for as long as it runs.
        let alive = || lock.try_lock().map(|()| _ = lock.unlock()).is_err();
        if !start && !alive() {
            return Ok(None);
        }
        let dir = spool(&endpoint);
        fs::create_dir_all(&dir)?;
        let time = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{}-{next}", std::process::id(), time.as_nanos());
        let (request, reply) = (dir.join(id.clone() + ".req"), dir.join(id + ".res"));
        put(&request, call)?;
        let (mut pause, mut checked, mut spawned) = (1, None::<Instant>, vec![]);
        loop {
            if let Ok(text) = fs::read_to_string(&reply) {
                let _ = fs::remove_file(&reply);
                return Ok(Some(serde_json::from_str(&text)?));
            }
            if checked.is_none_or(|at| at.elapsed() > Duration::from_millis(200)) {
                checked = Some(Instant::now());
                if !alive() && !reply.exists() {
                    // It may have taken the request with it, or be about to start.
                    let last = spawned.last().map(Instant::elapsed);
                    if last.is_none_or(|t| t > Duration::from_secs(3)) {
                        if spawned.len() == 3 {
                            let _ = fs::remove_file(&request);
                            let why = fs::read_to_string(endpoint.with_extension("err"));
                            let why = why.unwrap_or_else(|_| "it stopped without a reason".into());
                            return Err(format!("cannot run the background process: {why}").into());
                        }
                        put(&request, call)?;
                        self.spawn()?;
                        spawned.push(Instant::now());
                    }
                }
            }
            thread::sleep(Duration::from_millis(pause));
            pause = (pause * 2).min(10);
        }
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

    fn answer(self: &Arc<Self>, call: &Value) -> Value {
        self.active.fetch_add(1, Ordering::SeqCst);
        let reply = match self.run(call) {
            Ok(value) => json!({"ok":value}),
            Err(Failure::Busy(what)) => json!({"busy":what}),
            Err(Failure::Failed(why)) => json!({"error":why}),
        };
        *self.used.lock().unwrap() = Instant::now();
        self.active.fetch_sub(1, Ordering::SeqCst);
        reply
    }

    /// Take new requests out of the directory and answer each in a thread.
    fn accept(self: &Arc<Self>, dir: &Path) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "req") {
                continue;
            }
            let call = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            if fs::remove_file(&path).is_err() {
                continue;
            }
            let Some(call) = call else { continue };
            let (daemon, reply) = (self.clone(), path.with_extension("res"));
            thread::spawn(move || {
                if call["op"] == "stop" {
                    let servers = daemon.servers.lock().unwrap();
                    servers.values().for_each(|s| s.stop());
                    let _ = put(&reply, &json!({"ok":true}));
                    std::process::exit(0);
                }
                let _ = put(&reply, &daemon.answer(&call));
            });
        }
    }
}

// Files whose client was interrupted before it could read them.
fn tidy(dir: &Path, age: Duration) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok();
        let old = old.and_then(|t| t.elapsed().ok()).is_some_and(|t| t >= age);
        if old && entry.path().extension().is_some_and(|e| e != "req") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn serve(root: &Path) -> Result<()> {
    let path = endpoint(root)?;
    let error = path.with_extension("err");
    let _ = fs::remove_file(&error);
    run(root, &path).inspect_err(|e| _ = fs::write(error, e.to_string()))
}

fn run(root: &Path, path: &Path) -> Result<()> {
    let lock = lock(path)?;
    // A client looking for a daemon holds the lock for an instant.
    let free = |_| {
        let free = lock.try_lock().is_ok();
        if !free {
            thread::sleep(Duration::from_millis(5));
        }
        free
    };
    if !(0..20).any(free) {
        return Ok(());
    }
    let dir = spool(path);
    fs::create_dir_all(&dir)?;
    tidy(&dir, Duration::ZERO);
    let daemon = Arc::new(Daemon {
        root: root.to_owned(),
        registry: Registry::load()?,
        servers: Mutex::default(),
        active: AtomicUsize::new(0),
        used: Mutex::new(Instant::now()),
    });
    let idle = seconds("ST_IDLE", IDLE);
    let (mut rest, mut checked, mut tidied) = (0, Instant::now(), Instant::now());
    loop {
        daemon.accept(&dir);
        let quiet = daemon.used.lock().unwrap().elapsed();
        let busy = daemon.active.load(Ordering::SeqCst) > 0 || quiet < Duration::from_secs(2);
        thread::sleep(Duration::from_millis(if busy { 3 } else { 25 }));
        if checked.elapsed() < Duration::from_millis(250) {
            continue;
        }
        checked = Instant::now();
        if daemon.active.load(Ordering::SeqCst) > 0 {
            rest = 0;
            continue;
        }
        if quiet >= idle || !root.is_dir() {
            break;
        }
        if tidied.elapsed() > Duration::from_secs(60) {
            tidy(&dir, Duration::from_secs(60));
            tidied = Instant::now();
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
    daemon.servers.lock().unwrap().clear();
    Ok(())
}
