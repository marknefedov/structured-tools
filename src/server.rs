//! One language server process and what it knows about the files on disk.
use crate::lsp::{Encoding, frame, items, message, path, read_frame, uri};
use crate::registry::Resolved;
use crate::{Error, Result};
use process_wrap::std::{ChildWrapper, CommandWrap};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const OPEN: usize = 48;
const BATCH: usize = 40;
const TSSERVER: &str = "typescript.tsserverRequest";
const QUIET: Duration = Duration::from_millis(1200);

/// How a server reports errors.
enum Way {
    /// It answers a request for one file.
    Pull,
    /// It sends them by itself after a file is opened.
    Push,
    TypeScript,
}

/// Why a query has no answer yet.
#[derive(Clone)]
pub enum Failure {
    /// Still loading or indexing. Asking again later can succeed.
    Busy(String),
    Failed(String),
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Failed(e.to_string())
    }
}
type Answer<T> = std::result::Result<T, Failure>;
type Reply = SyncSender<std::result::Result<Value, (i64, String)>>;

#[derive(Default)]
struct State {
    dead: Option<String>,
    capabilities: Option<Value>,
    /// Whether a server that reports it has finished loading.
    quiet: Option<bool>,
    progress: BTreeMap<String, (String, String)>,
    diagnostics: HashMap<PathBuf, (Instant, Value)>,
    pending: HashMap<u64, Reply>,
}

struct Shared {
    name: String,
    settings: Value,
    folder: Value,
    state: Mutex<State>,
    changed: Condvar,
    out: Sender<Vec<u8>>,
}

struct Document {
    path: PathBuf,
    text: String,
    version: i64,
}

type Stamps = HashMap<String, (u128, u64)>;

pub struct Server {
    pub place: Resolved,
    shared: Arc<Shared>,
    next: AtomicU64,
    documents: Mutex<VecDeque<Document>>,
    files: Mutex<Stamps>,
    child: Mutex<Box<dyn ChildWrapper>>,
}

fn initialize(place: &Resolved, folder: &Value) -> Value {
    json!({"processId":std::process::id(),"rootUri":folder["uri"],"workspaceFolders":[folder],
        "initializationOptions":place.spec.options,
        "capabilities":{
            "general":{"positionEncodings":["utf-8","utf-16"]},
            "window":{"workDoneProgress":true},
            "experimental":{"serverStatusNotification":true},
            "workspace":{"configuration":true,"workspaceFolders":true,
                "didChangeWatchedFiles":{"dynamicRegistration":true,"relativePatternSupport":true},
                "workspaceEdit":{"documentChanges":true,"resourceOperations":["rename"]}},
            "textDocument":{"synchronization":{},"references":{},"rename":{},
                "definition":{"linkSupport":true},"implementation":{"linkSupport":true},
                "diagnostic":{},"publishDiagnostics":{"versionSupport":true},
                "documentSymbol":{"hierarchicalDocumentSymbolSupport":true}}}})
}

impl Server {
    /// Start without waiting. Queries wait for the parts they need.
    pub fn start(place: Resolved) -> Result<Self> {
        let files = stamps(&place);
        let mut command = CommandWrap::with_new(&place.program, |c| {
            c.args(&place.spec.command[1..])
                .current_dir(&place.root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        });
        #[cfg(unix)]
        command.wrap(process_wrap::std::ProcessGroup::leader());
        #[cfg(windows)]
        command
            .wrap(process_wrap::std::CreationFlags(0x0800_0000))
            .wrap(process_wrap::std::JobObject);
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", place.program.display()))?;
        let mut input = child.stdin().take().ok_or("no standard input")?;
        let output = child.stdout().take().ok_or("no standard output")?;
        let mut errors = child.stderr().take().ok_or("no standard error")?;
        let (out, queue): (_, Receiver<Vec<u8>>) = channel();
        // A server can stop reading while it writes. Never block on both.
        thread::spawn(move || {
            for data in queue {
                if input.write_all(&data).and_then(|()| input.flush()).is_err() {
                    break;
                }
            }
        });
        let name = place.root.file_name().unwrap_or_default().to_string_lossy();
        let folder = json!({"uri":uri(&place.root),"name":name});
        let shared = Arc::new(Shared {
            name: place.spec.name.clone(),
            settings: place.spec.options.clone(),
            folder,
            state: Mutex::new(State {
                // pyright answers from open files alone until it has listed the rest.
                quiet: place.spec.name.contains("pyright").then_some(false),
                ..State::default()
            }),
            changed: Condvar::new(),
            out,
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let tail = log.clone();
        let drain = thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = errors.read(&mut buffer) {
                let mut tail = tail.lock().unwrap();
                tail.extend_from_slice(&buffer[..n]);
                let extra = tail.len().saturating_sub(2048);
                tail.drain(..extra);
            }
        });
        let reader = shared.clone();
        thread::spawn(move || {
            let mut input = BufReader::with_capacity(1 << 16, output);
            let end = loop {
                match read_frame(&mut input) {
                    Ok(Some(message)) => reader.receive(message),
                    Ok(None) => break "exited".to_owned(),
                    Err(e) => break format!("sent an invalid message: {e}"),
                }
            };
            // Its last words usually name the fix.
            for _ in 0..20 {
                if drain.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let log = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
            reader.die(&end, &log);
        });
        shared.send(&json!({"jsonrpc":"2.0","id":0,"method":"initialize",
            "params":initialize(&place, &shared.folder)}));
        Ok(Self {
            place,
            shared,
            next: AtomicU64::new(1),
            documents: Mutex::default(),
            files: Mutex::new(files),
            child: Mutex::new(child),
        })
    }

    pub fn alive(&self) -> bool {
        self.shared.lock().dead.is_none()
    }

    pub fn running(&self) -> bool {
        self.shared.lock().capabilities.is_some()
    }

    pub fn status(&self) -> Value {
        let state = self.shared.lock();
        let ready = state.dead.is_none() && state.capabilities.is_some();
        let busy = self.shared.busy(&state);
        json!({"server":self.place.spec.name,"root":self.place.root,"pid":self.child.lock().unwrap().id(),
            "ready":ready && busy.is_none(),"progress":busy})
    }

    pub fn encoding(&self) -> Encoding {
        let state = self.shared.lock();
        let name = state
            .capabilities
            .as_ref()
            .and_then(|c| c["positionEncoding"].as_str());
        Encoding::parse(name.unwrap_or_default())
    }

    /// Wait for startup and indexing.
    pub fn ready(&self, deadline: Instant) -> Answer<()> {
        let mut state = self.shared.lock();
        loop {
            if let Some(why) = &state.dead {
                return Err(Failure::Failed(why.clone()));
            }
            let busy = self.shared.busy(&state);
            if state.capabilities.is_some() && busy.is_none() {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::Busy(busy.unwrap_or_else(|| "starting".into())));
            }
            state = self.shared.changed.wait_timeout(state, left).unwrap().0;
        }
    }

    // Agents edit files behind the server's back. Compare the tree with the
    // last query and report the difference before asking anything.
    pub fn sync(&self) {
        let mut files = self.files.lock().unwrap();
        let now = stamps(&self.place);
        let mut changes = vec![];
        let event =
            |path: &str, kind: u8| json!({"uri":uri(&self.place.root.join(path)),"type":kind});
        for (path, stamp) in &now {
            match files.get(path) {
                None => changes.push(event(path, 1)),
                Some(old) if old != stamp => changes.push(event(path, 2)),
                Some(_) => {}
            }
        }
        changes.extend(
            files
                .keys()
                .filter(|p| !now.contains_key(*p))
                .map(|p| event(p, 3)),
        );
        if !changes.is_empty() {
            let mut documents = self.documents.lock().unwrap();
            documents.retain_mut(|d| match std::fs::read(&d.path) {
                Ok(bytes) => {
                    self.update(d, String::from_utf8_lossy(&bytes).into_owned());
                    true
                }
                Err(_) => {
                    self.close(d);
                    false
                }
            });
            drop(documents);
            self.shared.notify(
                "workspace/didChangeWatchedFiles",
                json!({"changes":changes}),
            );
            // gopls can hold these events back. Opening any file flushes them.
            if self.place.spec.name == "gopls"
                && let Some(path) = now.keys().find(|p| p.ends_with(".go"))
                && let Ok(bytes) = std::fs::read(self.place.root.join(path))
            {
                let document = json!({"uri":uri(&self.place.root.join(path)),"languageId":"go",
                    "version":1,"text":String::from_utf8_lossy(&bytes)});
                let close = json!({"textDocument":{"uri":document["uri"]}});
                self.shared
                    .notify("textDocument/didOpen", json!({"textDocument":document}));
                self.shared.notify("textDocument/didClose", close);
            }
        }
        *files = now;
    }

    fn update(&self, document: &mut Document, text: String) {
        if document.text == text {
            return;
        }
        document.version += 1;
        self.shared.notify(
            "textDocument/didChange",
            json!({"textDocument":{"uri":uri(&document.path),"version":document.version},
                "contentChanges":[{"text":text}]}),
        );
        document.text = text;
    }

    fn close(&self, document: &Document) {
        self.shared.lock().diagnostics.remove(&document.path);
        self.shared.notify(
            "textDocument/didClose",
            json!({"textDocument":{"uri":uri(&document.path)}}),
        );
    }

    /// Keep recent documents open, so the server keeps their project loaded.
    fn open(&self, file: &Path) -> Result<()> {
        let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut documents = self.documents.lock().unwrap();
        if let Some(i) = documents.iter().position(|d| d.path == file) {
            let mut document = documents.remove(i).unwrap();
            self.update(&mut document, text);
            documents.push_back(document);
            return Ok(());
        }
        if documents.len() >= OPEN
            && let Some(old) = documents.pop_front()
        {
            self.close(&old);
        }
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let language = self.place.spec.languages.iter().find(|(e, _)| e == ext);
        let language = language.map_or(self.place.language.as_str(), |(_, id)| id);
        self.shared.notify(
            "textDocument/didOpen",
            json!({"textDocument":{"uri":uri(file),"languageId":language,"version":1,"text":text}}),
        );
        documents.push_back(Document {
            path: file.to_owned(),
            text,
            version: 1,
        });
        Ok(())
    }

    /// Ask about a file, or about a zero-based line and byte column in it.
    pub fn ask(
        &self,
        file: &Path,
        at: Option<(usize, usize)>,
        method: &str,
        extra: &Value,
        deadline: Instant,
    ) -> Answer<Value> {
        self.ready(deadline)?;
        if self.place.spec.opens {
            self.open(file)?;
        }
        let mut params = json!({"textDocument":{"uri":uri(file)}});
        if let Some((line, byte)) = at {
            let bytes = std::fs::read(file).map_err(|e| Failure::Failed(e.to_string()))?;
            let text = String::from_utf8_lossy(&bytes);
            let row = text.lines().nth(line).unwrap_or_default();
            let column = self.encoding().column(row, byte.min(row.len()));
            params["position"] = json!({"line":line,"character":column});
        }
        for (key, value) in extra.as_object().into_iter().flatten() {
            params[key] = value.clone();
        }
        self.request(method, &params, deadline)
    }

    fn request(&self, method: &str, params: &Value, deadline: Instant) -> Answer<Value> {
        let mut pause = Duration::from_millis(20);
        loop {
            let id = self.next.fetch_add(1, Ordering::Relaxed);
            let (reply, answer) = sync_channel(1);
            {
                let mut state = self.shared.lock();
                if let Some(why) = &state.dead {
                    return Err(Failure::Failed(why.clone()));
                }
                state.pending.insert(id, reply);
            }
            self.shared
                .send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
            let left = deadline.saturating_duration_since(Instant::now());
            match answer.recv_timeout(left) {
                Ok(Ok(value)) => return Ok(value),
                // The server dropped the request because its state moved on.
                Ok(Err((-32802..=-32800, _))) if Instant::now() + pause < deadline => {
                    thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(500));
                }
                Ok(Err((_, text))) => {
                    return Err(Failure::Failed(format!("{}: {text}", self.shared.name)));
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.shared.lock().pending.remove(&id);
                    self.shared.notify("$/cancelRequest", json!({"id":id}));
                    let state = self.shared.lock();
                    let what = self.shared.busy(&state);
                    return Err(Failure::Busy(what.unwrap_or_else(|| "loading".into())));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let why = self.shared.lock().dead.clone();
                    return Err(Failure::Failed(
                        why.unwrap_or_else(|| "server stopped".into()),
                    ));
                }
            }
        }
    }

    /// The errors and warnings of each file, or why there are none. The first
    /// `own` files decide which projects are loaded. The answer is null for a
    /// later file outside them.
    pub fn diagnostics(
        &self,
        files: &[&Path],
        own: usize,
        deadline: Instant,
    ) -> Vec<Answer<Value>> {
        let way = self.ready(deadline).map(|()| {
            let state = self.shared.lock();
            let abilities = state.capabilities.as_ref();
            let provider = abilities.map(|c| &c["diagnosticProvider"]);
            let commands = abilities.map(|c| items(&c["executeCommandProvider"]["commands"]));
            if commands.is_some_and(|c| c.iter().any(|c| c == TSSERVER)) {
                Way::TypeScript
            } else if provider.is_some_and(|p| p.is_object() || *p == true) {
                Way::Pull
            } else {
                Way::Push
            }
        });
        match way {
            Err(why) => files.iter().map(|_| Err(why.clone())).collect(),
            Ok(Way::Pull) => files.iter().map(|file| self.pull(file, deadline)).collect(),
            Ok(Way::Push) => files
                .chunks(BATCH)
                .flat_map(|batch| self.pushed(batch, deadline))
                .collect(),
            Ok(Way::TypeScript) => {
                let (own, rest) = files.split_at(own.min(files.len()));
                let mut out = vec![];
                for file in own {
                    let opened = self.open(file).map_err(Failure::from);
                    out.push(opened.and_then(|()| self.typescript(file, deadline)));
                }
                for file in rest {
                    out.push(match self.typescript(file, deadline) {
                        Err(Failure::Failed(why)) if why.contains("No Project") => Ok(Value::Null),
                        answer => answer,
                    });
                }
                out
            }
        }
    }

    // Reports from typescript-language-server arrive in parts with nothing to
    // mark the last one, so ask the compiler behind it.
    fn typescript(&self, file: &Path, deadline: Instant) -> Answer<Value> {
        let mut out = vec![];
        for request in ["syntacticDiagnosticsSync", "semanticDiagnosticsSync"] {
            let params = json!({"command":TSSERVER,"arguments":[request,
                {"file":file,"includeLinePosition":true}]});
            let reply = self.request("workspace/executeCommand", &params, deadline)?;
            for row in items(&reply["body"]) {
                let place = |at: &Value| {
                    let zero = |n: &Value| n.as_u64().unwrap_or(1).saturating_sub(1);
                    json!({"line":zero(&at["line"]),"character":zero(&at["offset"])})
                };
                let severity = match row["category"].as_str() {
                    Some("error") => 1,
                    Some("warning") => 2,
                    _ => 4,
                };
                out.push(
                    json!({"severity":severity,"message":row["message"],"range":{
                    "start":place(&row["startLocation"]),"end":place(&row["endLocation"])}}),
                );
            }
        }
        Ok(json!(out))
    }

    fn pull(&self, file: &Path, deadline: Instant) -> Answer<Value> {
        if self.place.spec.opens {
            self.open(file)?;
        }
        let params = json!({"textDocument":{"uri":uri(file)}});
        let report = self.request("textDocument/diagnostic", &params, deadline)?;
        Ok(report.get("items").cloned().unwrap_or(json!([])))
    }

    // Some servers only send reports by themselves after a file is opened, and
    // never say which is the last. Syntax errors often come first and types
    // later, so open several files and wait until nothing more arrives.
    fn pushed(&self, files: &[&Path], deadline: Instant) -> Vec<Answer<Value>> {
        let since = Instant::now();
        let opened: Vec<_> = files.iter().map(|file| self.open(file)).collect();
        let mut state = self.shared.lock();
        let late = loop {
            if let Some(why) = &state.dead {
                let why = Failure::Failed(why.clone());
                return files.iter().map(|_| Err(why.clone())).collect();
            }
            let now = Instant::now();
            let reports = || files.iter().map(|file| state.diagnostics.get(*file));
            let last = reports().flatten().map(|(at, _)| *at).max();
            let quiet = last.unwrap_or(since).max(since) + QUIET;
            let all = reports()
                .zip(&opened)
                .all(|(r, open)| r.is_some() || open.is_err());
            if all && now >= quiet {
                break false;
            }
            if now >= deadline {
                break true;
            }
            let until = if all { quiet } else { deadline };
            let wait = until.min(deadline).saturating_duration_since(now);
            let wait = wait.max(Duration::from_millis(5));
            state = self.shared.changed.wait_timeout(state, wait).unwrap().0;
        };
        let rows = files.iter().zip(opened).map(|(file, open)| {
            open?;
            match state.diagnostics.get(*file) {
                Some((_, rows)) if !late => Ok(rows.clone()),
                _ => Err(Failure::Busy("type checking".into())),
            }
        });
        rows.collect()
    }

    pub fn stop(&self) {
        let _ = self.child.lock().unwrap().start_kill();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
        let _ = self.child.lock().unwrap().wait();
    }
}

fn stamps(place: &Resolved) -> Stamps {
    let mut names: Vec<String> = place
        .spec
        .languages
        .iter()
        .map(|(ext, _)| format!("*.{ext}"))
        .collect();
    names.extend(
        [
            "go.mod",
            "go.sum",
            "go.work",
            "Cargo.toml",
            "Cargo.lock",
            "tsconfig*.json",
            "jsconfig.json",
            "package.json",
            "pyproject.toml",
            "pyrightconfig.json",
            "compile_commands.json",
        ]
        .map(str::to_owned),
    );
    names.extend(place.spec.roots.iter().cloned());
    let (list, _) = crate::scan::files(&place.root, &names);
    let stamp = |path: String| {
        let meta = place.root.join(&path).metadata().ok()?;
        let time = meta.modified().ok()?;
        let time = time.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some((path, (time.as_nanos(), meta.len())))
    };
    list.into_iter().filter_map(stamp).collect()
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    fn send(&self, message: &Value) {
        let _ = self.out.send(frame(message));
    }
    fn notify(&self, method: &str, params: Value) {
        self.send(&message(method, params));
    }

    fn busy(&self, state: &State) -> Option<String> {
        let working = state.progress.values().find(|(title, _)| {
            let title = title.to_ascii_lowercase();
            [
                "index",
                "load",
                "setting up",
                "fetching",
                "building",
                "roots scanned",
            ]
            .iter()
            .any(|w| title.contains(w))
        });
        let text = working.map(|(title, text)| format!("{title} {text}").trim().to_owned());
        match state.quiet {
            Some(true) => None,
            Some(false) => Some(text.unwrap_or_else(|| "loading the workspace".into())),
            None if self.name == "rust-analyzer" => Some("loading the workspace".into()),
            None => text,
        }
    }

    fn die(&self, end: &str, log: &str) {
        let mut state = self.lock();
        if state.dead.is_none() {
            let words: Vec<_> = log.split_whitespace().collect();
            let log = words.join(" ");
            let log = &log[log.ceil_char_boundary(log.len().saturating_sub(400))..];
            let gap = if log.is_empty() { "" } else { ": " };
            state.dead = Some(format!("{} {end}{gap}{log}", self.name));
        }
        state.pending.clear();
        self.changed.notify_all();
    }

    fn receive(&self, mut message: Value) {
        let method = message["method"].as_str().map(str::to_owned);
        let id = message.get("id").cloned().filter(|id| !id.is_null());
        match (method, id) {
            (None, Some(id)) => self.answer(&id, &mut message),
            (Some(method), Some(id)) => self.serve(&method, &id, &message["params"]),
            (Some(method), None) => self.note(&method, &message["params"]),
            (None, None) => {}
        }
    }

    fn answer(&self, id: &Value, message: &mut Value) {
        let Some(id) = id.as_u64() else { return };
        let error = message.get("error").filter(|e| !e.is_null()).map(|e| {
            let text = e["message"].as_str().unwrap_or("no reason given");
            (e["code"].as_i64().unwrap_or(0), text.to_owned())
        });
        if id == 0 {
            if let Some((_, text)) = error {
                self.lock().dead = Some(format!("{} failed to start: {text}", self.name));
            } else {
                self.notify("initialized", json!({}));
                // pyright 1.1.407 loads nothing until it hears about settings.
                let settings = json!({"settings":{}});
                self.notify("workspace/didChangeConfiguration", settings);
                self.lock().capabilities = Some(message["result"]["capabilities"].take());
            }
            self.changed.notify_all();
            return;
        }
        if let Some(reply) = self.lock().pending.remove(&id) {
            let _ = reply.send(error.map_or_else(|| Ok(message["result"].take()), Err));
        }
    }

    fn serve(&self, method: &str, id: &Value, params: &Value) {
        let result = match method {
            "workspace/configuration" => {
                let rows = params["items"].as_array().map_or(0, Vec::len);
                let row = |i: usize| match params["items"][i]["section"].as_str() {
                    Some("gopls" | "rust-analyzer") => self.settings.clone(),
                    _ => Value::Null,
                };
                (0..rows).map(row).collect()
            }
            "workspace/workspaceFolders" => json!([self.folder]),
            "workspace/applyEdit" => json!({"applied":false}),
            "client/registerCapability"
            | "client/unregisterCapability"
            | "window/workDoneProgress/create"
            | "window/showMessageRequest" => Value::Null,
            other if other.ends_with("/refresh") => Value::Null,
            _ => {
                return self.send(&json!({"jsonrpc":"2.0","id":id,
                    "error":{"code":-32601,"message":"not supported"}}));
            }
        };
        self.send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
    }

    fn note(&self, method: &str, params: &Value) {
        let mut state = self.lock();
        match method {
            "window/logMessage" => {
                let text = params["message"].as_str().unwrap_or_default();
                if !text.contains("source file") || text.starts_with("Searching") {
                    return;
                }
                state.quiet = state.quiet.map(|_| true);
            }
            "experimental/serverStatus" => state.quiet = params["quiescent"].as_bool(),
            "$/progress" => {
                let token = params["token"].to_string();
                let value = &params["value"];
                let text = value["message"].as_str().unwrap_or_default().to_owned();
                match value["kind"].as_str() {
                    Some("begin") => {
                        let title = value["title"].as_str().unwrap_or_default().to_owned();
                        state.progress.insert(token, (title, text));
                    }
                    Some("end") => _ = state.progress.remove(&token),
                    _ => {
                        if let Some(row) = state.progress.get_mut(&token) {
                            row.1 = text;
                        }
                    }
                }
            }
            "textDocument/publishDiagnostics" => {
                if let Some(path) = params["uri"].as_str().and_then(path) {
                    let rows = params["diagnostics"].clone();
                    state.diagnostics.insert(path, (Instant::now(), rows));
                }
            }
            _ => return,
        }
        drop(state);
        self.changed.notify_all();
    }
}
