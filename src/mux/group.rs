use super::*;
use crate::lsp::{PositionEncoding, file_path, uri_key};
use crate::registry::{Role, exe_stem};
use crate::tools::{Query, Source};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use tokio::sync::{OwnedMutexGuard, oneshot};

type Reply<T> = oneshot::Sender<Result<T>>;
pub(super) type Wait<T> = oneshot::Receiver<Result<T>>;
type Rev = Arc<Mutex<Revisions>>;
type Stderr = mpsc::Sender<Arc<Vec<u8>>>;
type Guard = Option<OwnedMutexGuard<()>>;
pub(super) const CHANGED: &str = "editor state changed during lookup, retry";
const UNKNOWN: &str =
    "editor disconnected or timed out, edit outcome unknown. Check before retrying";
const CALLBACK_LIMIT: Duration = Duration::from_secs(30);
const DOC_OPS: &str =
    "documentSymbol,hover,signatureHelp,documentHighlight,diagnostic,definition,typeDefinition";
const NULL_CB: &str = "window/workDoneProgress/create,window/showMessageRequest,client/registerCapability,client/unregisterCapability";

fn limit(key: &str, fallback: u64, max: u64) -> Duration {
    let v = std::env::var(key).ok().and_then(|v| v.parse().ok());
    Duration::from_secs(v.filter(|v| (1..=max).contains(v)).unwrap_or(fallback))
}
pub(crate) const INDEXING: &str = "workspace still indexing, retry shortly";
pub(crate) fn request_limit() -> Duration {
    limit("STRUCTURED_TOOLS_TIMEOUT_SECS", 100, 3600)
}
pub(super) fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
impl Out {
    fn notify(&mut self, method: &str, params: Value) {
        self.send(notification(method, params))
    }
    fn err(&mut self, id: Value, code: i64, msg: impl AsRef<str>) {
        self.send(error(id, code, msg))
    }
}
fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}
fn response(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
pub(super) fn local(uri: &Value) -> Option<PathBuf> {
    file_path(uri.as_str()?)?.canonicalize().ok()
}
pub(super) fn extension(path: &Path) -> Option<String> {
    let ext = path.extension().or_else(|| path.file_name())?;
    Some(ext.to_str()?.to_ascii_lowercase())
}

#[derive(Default)]
pub(super) struct Revisions {
    pub seq: u64,
    global: u64,
    changed: HashMap<String, u64>,
}
impl Revisions {
    pub fn bump(&mut self, uri: Option<&str>) {
        self.seq += 1;
        match uri {
            Some(k) => _ = self.changed.insert(k.into(), self.seq),
            None => (self.global, self.changed) = (self.seq, HashMap::new()),
        }
    }
    pub fn valid(&self, since: u64, uri: Option<&str>) -> bool {
        match uri {
            Some(k) => self.global <= since && self.changed.get(k).is_none_or(|&r| r <= since),
            None => self.seq == since,
        }
    }
}
pub(super) struct Peer {
    out: Out,
    stderr: Stderr,
    init_id: Value,
    pub params: Value,
    ready: bool,
    shutdown: bool,
    pub open: BTreeMap<String, Value>,
    pub desynced: HashSet<String>,
    queued: Vec<Value>,
    queued_bytes: usize,
    warnings: HashSet<String>,
}
impl Peer {
    pub fn new(out: Out, stderr: Stderr, init_id: Value, params: Value) -> Self {
        Self {
            out,
            stderr,
            init_id,
            params,
            ready: false,
            shutdown: false,
            open: BTreeMap::new(),
            desynced: HashSet::new(),
            queued: vec![],
            queued_bytes: 0,
            warnings: HashSet::new(),
        }
    }
    pub fn fail(&mut self, err: crate::Error) {
        self.out.err(self.init_id.take(), -32603, err.to_string());
    }
    fn key(&self, uri: &str) -> String {
        let hit = self.open.iter().find(|(_, d)| d["uri"] == uri);
        hit.map_or_else(|| uri_key(uri), |(k, _)| k.clone())
    }
    pub fn owns(&self, key: &str) -> bool {
        self.open.contains_key(key) || self.desynced.contains(key)
    }
    pub fn can_edit(&self) -> bool {
        let cap = &self.params["capabilities"]["workspace"]["applyEdit"];
        self.ready && !self.shutdown && *cap == true
    }
    fn diagnostic(&mut self, key: &str, mut msg: Value) {
        if let Some(doc) = self.open.get(key) {
            msg["params"]["uri"] = doc["uri"].clone();
            if !msg["params"]["version"].is_null() {
                msg["params"]["version"] = doc["version"].clone();
            }
        }
        self.out.send(msg);
    }
}

struct Pending(Id, Value, String, u64, Option<Instant>);
enum Callback {
    Server(Value, String, Value),
    Edit(Reply<Value>, Vec<String>, Guard),
}
struct Read {
    reply: Reply<(Value, i64)>,
    rev: u64,
    uri: String,
    ver: i64,
    deadline: Instant,
    single: bool,
    push: bool,
    fresh: Option<Instant>,
    cold_typescript: bool,
    empty_at: Option<Instant>,
}
impl Read {
    fn accepts(&mut self, params: &Value) -> bool {
        if !self.push {
            return false;
        }
        let Some(opened) = self.fresh else {
            return true;
        };
        if !params["version"].is_null()
            || !params["diagnostics"].as_array().is_some_and(Vec::is_empty)
        {
            return true;
        }
        // A versionless clear from didClose can arrive just after the next
        // didOpen. Ignore it. Later empty reports can precede semantic
        // diagnostics, so give the server a short window to replace them.
        let now = Instant::now();
        if now.duration_since(opened) >= Duration::from_millis(100) {
            // On a cold TypeScript project, an empty syntax report can
            // precede the first type errors by more than 150 ms. Give
            // that first report extra time when the request allows it.
            let grace = if self.cold_typescript && self.empty_at.is_none() {
                500
            } else {
                150
            };
            self.empty_at = Some(now + Duration::from_millis(grace));
        }
        false
    }
}
struct Waiter(Source, Reply<Source>, bool, Instant);

pub(super) struct Group {
    pub gid: Id,
    pub command: Vec<OsString>,
    pub pid: u32,
    pub workspace_root: PathBuf,
    pub private: bool,
    pub seen: HashMap<String, String>,
    pub name: Option<String>,
    pub role: Option<Role>,
    pub keep_warm: bool,
    pub last_used: Instant,
    pub params: Value,
    pub peers: BTreeMap<Id, Peer>,
    pub result: Option<Value>,
    pub temporary: HashMap<String, Arc<String>>,
    pub versions: HashMap<String, Value>,
    revisions: Rev,
    out: Out,
    initialized: bool,
    config: Option<Value>,
    next: Id,
    requests: BTreeMap<Id, Pending>,
    tokens: HashMap<String, (Id, Id, Value, Option<Instant>)>,
    callbacks: HashMap<String, (Id, Option<Instant>, Callback)>,
    registrations: BTreeMap<String, Value>,
    // An open caller's document version can stay unchanged across an edit
    // to its callee. Record the workspace revision at publication as well.
    diagnostics: HashMap<String, (u64, Value)>,
    waiting: Vec<Waiter>,
    reads: HashMap<Id, Read>,
    started: Instant,
    warmup: Option<(Instant, bool)>,
    quiescent: Option<bool>,
    health: Option<String>,
    pub failure: Option<String>,
}
impl Group {
    pub fn new(gid: Id, out: Out, cmd: Vec<OsString>, pid: u32, root: PathBuf, rev: Rev) -> Self {
        let started = Instant::now();
        Self {
            gid,
            out,
            command: cmd,
            pid,
            workspace_root: root,
            revisions: rev,
            started,
            last_used: started,
            private: false,
            initialized: false,
            keep_warm: false,
            next: 0,
            params: Value::Null,
            result: None,
            config: None,
            name: None,
            role: None,
            warmup: None,
            quiescent: None,
            health: None,
            failure: None,
            peers: BTreeMap::new(),
            requests: BTreeMap::new(),
            registrations: BTreeMap::new(),
            tokens: HashMap::new(),
            callbacks: HashMap::new(),
            seen: HashMap::new(),
            reads: HashMap::new(),
            versions: HashMap::new(),
            diagnostics: HashMap::new(),
            temporary: HashMap::new(),
            waiting: vec![],
        }
    }
    pub fn begin(&mut self, mut params: Value, token: Option<(Id, Value)>) {
        self.params = params.clone();
        if let Some((id, orig)) = token {
            params["workDoneToken"] = self.token(id, "workDoneToken", orig);
        }
        let m = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":params});
        self.out.send(m);
    }
    fn out(&mut self, id: Id) -> &mut Out {
        &mut self.peers.get_mut(&id).unwrap().out
    }
    fn rev(&self) -> u64 {
        self.revisions.lock().unwrap().seq
    }
    fn valid(&self, since: u64, uri: Option<&str>) -> bool {
        self.revisions.lock().unwrap().valid(since, uri)
    }
    fn token(&mut self, client: Id, field: &str, orig: Value) -> Value {
        let k = format!("mux/{}/{}/{field}", self.gid, self.next);
        self.tokens
            .insert(k.clone(), (self.next, client, orig, None));
        json!(k)
    }
    fn bump(&self, uri: Option<&str>) {
        self.revisions.lock().unwrap().bump(uri);
    }
    pub fn headless(&self) -> bool {
        self.peers.is_empty()
    }
    pub fn idle(&self) -> bool {
        let busy = !self.waiting.is_empty() || !self.reads.is_empty() || !self.callbacks.is_empty();
        self.headless() && self.keep_warm && !self.private && !busy
    }
    pub fn transitioning(&self) -> bool {
        self.peers.values().any(|p| !p.queued.is_empty())
    }
    pub fn server_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or_else(|| self.result.as_ref()?["serverInfo"]["name"].as_str())
            .or_else(|| exe_stem(Path::new(&self.command[0])))
    }
    fn encoding(&self) -> PositionEncoding {
        PositionEncoding::from_capabilities(self.result.as_ref())
    }
    pub fn status(&self) -> Value {
        let mut status = json!({"pid":self.pid,"server":self.server_name(),"executable":simplified(Path::new(&self.command[0])),
            "root":simplified(&self.workspace_root),"editors":self.peers.len(),"encoding":self.encoding().as_str(),
            "private":self.private,"open_documents":self.versions.len()});
        if let Some(ready) = self.quiescent {
            status["indexing"] = json!(!ready);
        }
        if let Some(health) = &self.health {
            status["health"] = json!(health);
        }
        status
    }
    pub fn covers(&self, path: &Path) -> bool {
        let has = |u| local(u).is_some_and(|p| path.starts_with(p));
        match self.params["workspaceFolders"].as_array() {
            Some(fs) => fs.iter().any(|f| has(&f["uri"])),
            None => local(&self.params["rootUri"]).is_none_or(|p| path.starts_with(p)),
        }
    }
    pub fn compatible(&self, cmd: &[OsString], params: &Value) -> bool {
        if self.private || self.out.3 || !same_command(&self.command, cmd) {
            return false;
        }
        if self.params == *params || self.peers.values().any(|p| p.params == *params) {
            return true;
        }
        let uri = match params["workspaceFolders"].as_array().map(Vec::as_slice) {
            Some([f]) => &f["uri"],
            None => &params["rootUri"],
            _ => return false,
        };
        let ok = self.headless()
            && self.params["capabilities"]["experimental"]["serverStatusNotification"] == true
            && self.params["initializationOptions"] == params["initializationOptions"]
            && local(uri).is_some_and(|p| p == self.workspace_root);
        let caps = params["capabilities"].as_object();
        let ok_w = |v: &Value| {
            v.as_object()
                .is_some_and(|w| w.keys().all(|k| k == "applyEdit" || k == "workspaceEdit"))
        };
        ok && caps.is_some_and(|c| c.iter().all(|(k, v)| k == "workspace" && ok_w(v)))
    }
    pub fn stderr(&self, chunk: Arc<Vec<u8>>) {
        for p in self.peers.values().filter(|p| !p.shutdown) {
            _ = p.stderr.try_send(chunk.clone());
        }
    }
    pub fn warn(&mut self, msg: &str) {
        let m = json!({"type":2,"message":msg});
        for p in self.peers.values_mut() {
            if !p.shutdown && p.warnings.insert(msg.into()) && p.ready {
                p.out.notify("window/showMessage", m.clone());
            }
        }
    }
    pub fn attach(&mut self, id: Id, mut peer: Peer, private: bool) -> bool {
        self.bump(None);
        self.last_used = Instant::now();
        self.private |= private;
        if let Some(res) = &self.result {
            peer.out.send(response(peer.init_id.clone(), res.clone()));
        }
        self.peers.insert(id, peer);
        if self.peers.len() > 1 {
            self.peers.values_mut().for_each(|p| p.out.2 = 2048);
        }
        self.result.is_some()
    }
    pub fn must_split(&mut self, id: Id, msg: &Value) -> bool {
        let (p, m) = (&self.peers[&id], msg["method"].as_str().unwrap_or_default());
        if self.private || !p.ready || p.shutdown {
            return false;
        }
        let cfg = m == "workspace/didChangeConfiguration"
            && self.config.as_ref().is_some_and(|c| c != msg);
        if m == "workspace/didChangeWorkspaceFolders" || cfg {
            self.private = self.peers.len() == 1;
            return !self.private;
        }
        let (doc, open) = (&msg["params"]["textDocument"], m == "textDocument/didOpen");
        if (!open && m != "textDocument/didChange") || doc["uri"].as_str().is_none() {
            return false;
        }
        let (k, fs) = (
            p.key(doc["uri"].as_str().unwrap()),
            ["uri", "text", "languageId"],
        );
        let diff = |q: &Peer| fs.iter().any(|&f| q.open[&k][f] != doc[f]);
        let hit = |(&i, q): (&Id, &Peer)| {
            i != id && q.owns(&k) && (q.desynced.contains(&k) || !open || diff(q))
        };
        self.peers.iter().any(hit)
    }
    fn close(&mut self, key: &str, uri: &Value) {
        self.versions.remove(key);
        self.diagnostics.remove(key);
        let p = json!({"textDocument":{"uri":uri}});
        self.out.notify("textDocument/didClose", p);
    }
    pub fn migrate(&mut self, id: Id, msg: Value) -> Peer {
        if !self.registrations.is_empty() {
            let f = |r: &Value| json!({"id":r["id"],"method":r["method"]});
            let p =
                json!({"unregisterations":self.registrations.values().map(f).collect::<Vec<_>>()});
            self.notice(id, "client/unregisterCapability", p);
        }
        let mut p = self.detach(id);
        // Keep ownership visible until the replacement server can replay these snapshots.
        p.queued.extend(self.config.clone());
        p.queued.push(msg);
        p.queued_bytes = p.queued.iter().map(|m| m.to_string().len()).sum();
        p
    }
    pub fn detach(&mut self, id: Id) -> Peer {
        self.bump(None);
        self.last_used = Instant::now();
        self.tokens.retain(|_, (_, client, ..)| *client != id);
        self.fail_callbacks(|client, _| client == id);
        let mut peer = self.peers.remove(&id).unwrap();
        if self.peers.len() == 1 {
            self.peers.values_mut().next().unwrap().out.2 = 9216;
        }
        for key in peer.open.keys().chain(&peer.desynced) {
            if self.versions.contains_key(key) && !self.peers.values().any(|p| p.owns(key)) {
                let d = peer.open.get(key);
                let u = d.map_or_else(|| json!(key), |d| d["uri"].clone());
                self.close(key, &u);
            }
        }
        for (n, r) in self.requests.extract_if(.., |_, r| r.0 == id) {
            self.out.notify("$/cancelRequest", json!({"id":n}));
            peer.out.err(r.1, -32801, "editor session changed");
        }
        if self.headless() && self.result.is_some() && !self.initialized && self.keep_warm {
            self.initialize();
            self.flush();
        }
        peer
    }
    fn initialize(&mut self) {
        self.initialized = true;
        self.out.notify("initialized", json!({}));
        let ra = self.result.as_ref().unwrap()["serverInfo"]["name"] == "rust-analyzer";
        if self.headless() && ra {
            self.warmup = Some((Instant::now() + Duration::from_secs(1), false));
        }
    }
    pub fn client(&mut self, id: Id, mut msg: Value) {
        let Some(method) = msg["method"].as_str().map(str::to_owned) else {
            return self.callback_reply(id, msg);
        };
        let p = self.peers.get_mut(&id).unwrap();
        if p.shutdown {
            return;
        }
        if method == "shutdown" {
            p.shutdown = true;
            p.out.send(response(msg["id"].take(), Value::Null));
            return self.fail_callbacks(|c, _| c == id);
        }
        if method == "window/workDoneProgress/cancel" {
            for (k, t) in &self.tokens {
                if t.1 == id && t.2 == msg["params"]["token"] && t.3.is_none() {
                    msg["params"]["token"] = json!(k);
                    break;
                }
            }
            return self.out.send(msg);
        }
        if self.result.is_none() {
            let sz = msg.to_string().len();
            if p.ready && p.queued.len() < 258 && p.queued_bytes + sz <= QUEUE_BYTES {
                p.queued_bytes += sz;
                p.queued.push(msg);
            } else if let Some(n) = msg.get("id") {
                p.out.err(n.clone(), -32002, "server not initialized");
            } else if p.ready {
                p.out.3 = true;
            }
            return;
        }
        match method.as_str() {
            "initialized" => {
                if std::mem::replace(&mut p.ready, true) {
                    return;
                }
                for w in &p.warnings {
                    p.out
                        .notify("window/showMessage", json!({"type":2,"message":w}));
                }
                if !self.initialized {
                    self.initialize();
                } else if !self.registrations.is_empty() {
                    let p =
                        json!({"registrations":self.registrations.values().collect::<Vec<_>>()});
                    self.notice(id, "client/registerCapability", p);
                }
                return;
            }
            "$/cancelRequest" => {
                for (&n, r) in &mut self.requests {
                    if r.0 == id && r.1 == msg["params"]["id"] {
                        r.4.get_or_insert_with(Instant::now);
                        msg["params"]["id"] = json!(n);
                        return self.out.send(msg);
                    }
                }
                return;
            }
            "workspace/didChangeWorkspaceFolders" => {
                self.bump(None);
                let ev = &msg["params"]["event"];
                let mut fs = array(&self.params["workspaceFolders"]).to_vec();
                fs.retain(|f| !array(&ev["removed"]).iter().any(|r| r["uri"] == f["uri"]));
                fs.extend_from_slice(array(&ev["added"]));
                self.params["workspaceFolders"] = Value::Array(fs);
            }
            "workspace/didChangeConfiguration" if self.config.as_ref() == Some(&msg) => return,
            "workspace/didChangeConfiguration" => {
                self.bump(None);
                self.config = Some(msg.clone());
            }
            "textDocument/didOpen" | "textDocument/didClose" | "textDocument/didChange" => {
                return self.sync(id, msg);
            }
            _ => {}
        }
        if let Some(orig) = msg.get_mut("id").map(Value::take) {
            if self.requests.values().filter(|r| r.0 == id).count() >= 1024 {
                return self.out(id).err(orig, -32803, "too many pending requests");
            }
            self.next += 1;
            msg["id"] = json!(self.next);
            for k in ["workDoneToken", "partialResultToken"] {
                if !msg["params"][k].is_null() {
                    let tok = msg["params"][k].take();
                    msg["params"][k] = self.token(id, k, tok);
                }
            }
            self.requests
                .insert(self.next, Pending(id, orig, method, self.rev(), None));
        }
        self.out.send(msg);
    }
    fn sync(&mut self, id: Id, mut msg: Value) {
        let doc = &msg["params"]["textDocument"];
        let Some(u) = doc["uri"].as_str() else { return };
        let key = self.peers[&id].key(u);
        self.bump(Some(&key));
        self.release(&key);
        let enc = self.encoding();
        let other = self.peers.iter().any(|(&i, p)| i != id && p.owns(&key));
        let p = self.peers.get_mut(&id).unwrap();
        let desynced = p.desynced.remove(&key);
        match msg["method"].as_str().unwrap() {
            "textDocument/didOpen" => {
                if let Some(lang) = doc["languageId"].as_str().filter(|s| !s.is_empty())
                    && let Some(ext) = file_path(u).and_then(|p| extension(&p))
                {
                    self.seen.insert(ext, lang.into());
                }
                let old = p.open.insert(key.clone(), doc.clone());
                if other {
                    if let Some((_, d)) = self.diagnostics.get(&key) {
                        p.diagnostic(&key, d.clone());
                    }
                    return;
                }
                if self.versions.contains_key(&key) {
                    self.close(&key, &old.as_ref().unwrap_or(doc)["uri"]);
                }
            }
            "textDocument/didClose" => {
                let old = p.open.remove(&key);
                if (desynced || old.is_some()) && !other {
                    self.close(&key, &old.as_ref().unwrap_or(doc)["uri"]);
                }
                return;
            }
            _ => {
                let ch = &msg["params"]["contentChanges"];
                let ok = p.open.get_mut(&key).is_some_and(|old| {
                    old["version"] = doc["version"].clone();
                    update(&mut old["text"], ch, enc, !desynced).is_some()
                });
                if !ok {
                    p.desynced.insert(key.clone());
                }
                let ver = &mut msg["params"]["textDocument"]["version"];
                if let Some(old) = self.versions.get(&key).and_then(Value::as_i64)
                    && ver.as_i64().is_some_and(|v| v <= old)
                {
                    *ver = json!(old.saturating_add(1));
                }
                self.diagnostics.remove(&key);
            }
        }
        let ver = msg["params"]["textDocument"]["version"].clone();
        self.versions.insert(key, ver);
        self.out.send(msg);
    }
    pub fn server(&mut self, mut msg: Value) -> bool {
        let was = self.result.is_some();
        if !msg["method"].is_string() {
            self.reply(msg);
        } else if msg.get("id").is_some() {
            self.callback(msg);
        } else if msg["method"] == "$/cancelRequest" {
            let hit = self.callbacks.iter().find(
                |(_, (.., cb))| matches!(cb, Callback::Server(n, ..) if *n == msg["params"]["id"]),
            );
            if let Some((k, &(c, ..))) = hit {
                msg["params"]["id"] = json!(k);
                self.out(c).send(msg);
            }
        } else if msg["method"] == "$/progress"
            && let Some(k) = msg["params"]["token"].as_str()
            && let Some(&(_, c, ..)) = self.tokens.get(k)
        {
            let orig = if msg["params"]["value"]["kind"] == "end" {
                self.tokens.remove(k).unwrap().2
            } else {
                self.tokens[k].2.clone()
            };
            msg["params"]["token"] = orig;
            self.out(c).send(msg);
        } else if msg["method"] == "textDocument/publishDiagnostics" {
            if let Some(u) = msg["params"]["uri"].as_str() {
                let (key, ver) = (uri_key(u), &msg["params"]["version"]);
                let cur = self.versions.get(&key);
                let (open, ok) = (cur.is_some(), cur.is_none_or(|v| ver.is_null() || v == ver));
                if ok {
                    if open {
                        self.diagnostics
                            .insert(key.clone(), (self.rev(), msg.clone()));
                        let f = |(&id, r): (&Id, &mut Read)| {
                            (r.uri == key && r.accepts(&msg["params"])).then_some(id)
                        };
                        for id in self.reads.iter_mut().filter_map(f).collect::<Vec<_>>() {
                            self.finish(id, Ok(msg["params"]["diagnostics"].clone()));
                        }
                    }
                    for p in self.peers.values_mut().filter(|p| p.ready) {
                        p.diagnostic(&key, msg.clone());
                    }
                }
            }
        } else {
            if msg["method"] == "experimental/serverStatus" {
                let params = &msg["params"];
                if let Some(health) = params["health"].as_str() {
                    self.health = Some(health.to_owned());
                }
                if let Some(ready) = params["quiescent"].as_bool() {
                    // A workspace reload after initial startup can invalidate
                    // the index too. Repeated busy events must not reset the deadline.
                    if ready {
                        self.warmup = None;
                    } else if self.quiescent != Some(false) {
                        let since = if self.quiescent.is_none() {
                            self.started
                        } else {
                            Instant::now()
                        };
                        self.warmup = Some((since + Duration::from_secs(25), true));
                    }
                    self.quiescent = Some(ready);
                }
            }
            let no_res = self.result.is_none();
            let ok = |p: &&mut Peer| !p.shutdown && (p.ready || no_res);
            for p in self.peers.values_mut().filter(ok) {
                p.out.send(msg.clone());
            }
        }
        self.flush();
        !was && self.result.is_some()
    }
    fn reply(&mut self, mut msg: Value) {
        let Some(n) = msg["id"].as_u64() else { return };
        let exp = Some(Instant::now() + CALLBACK_LIMIT);
        for t in self.tokens.values_mut().filter(|t| t.0 == n) {
            t.3 = exp;
        }
        if n == 0 {
            self.out.3 |= !msg["error"].is_null();
            for p in self.peers.values_mut().filter(|p| !p.ready) {
                msg["id"] = p.init_id.clone();
                p.out.send(msg.clone());
            }
            if self.out.3 {
                let why = msg["error"]["message"]
                    .as_str()
                    .unwrap_or("no reason given");
                self.failure = Some(self.failed(why));
                return;
            }
            self.result = Some(msg["result"].take());
            if self.headless() {
                self.initialize();
            } else if let Some((&id, p)) = self.peers.iter_mut().find(|(_, p)| p.ready) {
                let (docs, mut q) = (std::mem::take(&mut p.open), std::mem::take(&mut p.queued));
                p.queued_bytes = 0;
                self.initialize();
                let cfg = |m: &Value| m["method"] == "workspace/didChangeConfiguration";
                if q.first().is_some_and(cfg) {
                    self.client(id, q.remove(0));
                }
                let open = |d| notification("textDocument/didOpen", json!({"textDocument":d}));
                for m in docs.into_values().map(open).chain(q) {
                    self.client(id, m);
                }
            }
            return;
        }
        if self.reads.contains_key(&n) {
            let res = if msg["error"].is_null() {
                Ok(msg["result"].take())
            } else {
                Err(format!("LSP error: {}", msg["error"]).into())
            };
            return self.finish(n, res);
        }
        let reqs = &mut self.requests;
        let Some(r) = reqs.remove(&n) else { return };
        msg["id"] = r.1;
        let check = |e: &mut Value| self.translate_edits(r.0, e, r.3);
        let ok = |e: &mut Value| check(e) == Some(true);
        let valid = match (r.2.as_str(), msg.get_mut("result")) {
            ("textDocument/codeAction", Some(Value::Array(xs))) => {
                let mut stale = false;
                xs.retain_mut(|a| {
                    let r = a.get_mut("edit").map(check);
                    stale |= r == Some(None);
                    r.is_none_or(|v| v == Some(true))
                });
                !stale
            }
            ("textDocument/codeAction", _) | (_, None) => true,
            ("codeAction/resolve", Some(v)) => v.get_mut("edit").is_none_or(ok),
            (_, Some(e)) => ok(e),
        };
        if !valid {
            msg = error(msg["id"].take(), -32801, "document version changed");
        }
        self.out(r.0).send(msg);
    }
    // None means the request snapshot drifted. A version mismatch only rules out that action.
    fn translate_edits(&self, id: Id, edit: &mut Value, since: u64) -> Option<bool> {
        let p = &self.peers[&id];
        for uri in edit_uris(edit) {
            let key = p.key(uri);
            if !self.valid(since, Some(&key)) {
                return None;
            }
            let clash = self.peers.iter().any(|(&i, q)| i != id && q.owns(&key));
            if p.desynced.contains(&key) || clash {
                return Some(false);
            }
        }
        for c in array(&edit["documentChanges"]) {
            let d = &c["textDocument"];
            if !d["version"].is_null()
                && let Some(k) = d["uri"].as_str().map(|u| p.key(u))
                && p.open.contains_key(&k)
                && self.versions.get(&k) != Some(&d["version"])
            {
                return Some(false);
            }
        }
        rewrite(p, edit);
        Some(true)
    }
    fn supports(&self, p: &Peer, method: &str) -> bool {
        let (sec, key) = match method {
            "workspace/configuration" => ("workspace", "configuration"),
            "workspace/workspaceFolders" => ("workspace", "workspaceFolders"),
            "workspace/applyEdit" => ("workspace", "applyEdit"),
            "window/workDoneProgress/create" => ("window", "workDoneProgress"),
            _ => return true,
        };
        self.params["capabilities"][sec][key] != true || p.params["capabilities"][sec][key] == true
    }
    fn apply_target(&self, edit: &Value) -> Option<(Id, u64)> {
        let ok = |p: &Peer| p.ready && !p.shutdown && self.supports(p, "workspace/applyEdit");
        let mut owner = None;
        for uri in edit_uris(edit) {
            for (&id, p) in &self.peers {
                if p.owns(&p.key(uri)) && (!ok(p) || owner.replace(id).is_some_and(|x| x != id)) {
                    return None;
                }
            }
        }
        let is_cmd = |r: &&Pending| r.2 == "workspace/executeCommand";
        let mut cmds = self.requests.values().filter(is_cmd);
        if let Some(r) = cmds.next()
            && cmds.all(|q| q.0 == r.0)
            && ok(&self.peers[&r.0])
            && owner.is_none_or(|id| id == r.0)
        {
            return Some((r.0, r.3));
        }
        let mut active = self.peers.iter().filter_map(|(&id, p)| ok(p).then_some(id));
        let id = owner.or_else(|| active.next().filter(|_| active.next().is_none()))?;
        Some((id, self.rev()))
    }
    fn notice(&mut self, id: Id, method: &str, params: Value) {
        self.next += 1;
        let m = json!({"jsonrpc":"2.0","id":format!("notice/{}/{}", self.gid, self.next),"method":method,"params":params});
        self.out(id).send(m);
    }
    fn register(&mut self, method: &str, params: &Value) {
        let key = match method {
            "client/registerCapability" => "registrations",
            "client/unregisterCapability" => "unregisterations",
            _ => return,
        };
        for r in array(&params[key]) {
            let Some(id) = r["id"].as_str() else { continue };
            match key {
                "registrations" => _ = self.registrations.insert(id.into(), r.clone()),
                _ => _ = self.registrations.remove(id),
            }
        }
    }
    fn callback(&mut self, mut msg: Value) {
        let method = msg["method"].as_str().unwrap().to_owned();
        let (orig, apply) = (msg["id"].take(), method == "workspace/applyEdit");
        let ready = |p: &Peer| !p.shutdown && (p.ready || self.result.is_none());
        let f = |(&id, p): (&Id, &Peer)| (ready(p) && self.supports(p, &method)).then_some(id);
        let active: Vec<_> = self.peers.iter().filter_map(f).collect();
        let target = if apply {
            let e = &mut msg["params"]["edit"];
            let t = self.apply_target(e);
            t.and_then(|(id, rev)| self.translate_edits(id, e, rev)?.then_some(id))
        } else {
            active.first().copied()
        };
        let Some(id) = target else {
            let f = |p: &Peer| ready(p) && !self.supports(p, &method);
            if !self.headless() && (apply || !self.peers.values().any(f)) {
                return self.unavailable(orig, &method);
            }
            self.register(&method, &msg["params"]);
            let (n, no_ed) = (array(&msg["params"]["items"]).len(), "no editor attached");
            let result = match method.as_str() {
                "workspace/configuration" => json!(vec![Value::Null; n]),
                "workspace/workspaceFolders" => self.params["workspaceFolders"].clone(),
                m if m.ends_with("/refresh") || NULL_CB.split(',').any(|s| s == m) => Value::Null,
                "workspace/applyEdit" => json!({"applied":false,"failureReason":no_ed}),
                _ => return self.out.err(orig, -32601, "Unsupported client method"),
            };
            return self.out.send(response(orig, result));
        };
        if method.ends_with("/refresh") || method == "window/workDoneProgress/create" {
            let f = |&o: &Id| self.notice(o, &method, msg["params"].clone());
            active[1..].iter().for_each(f);
        }
        let reg = method == "client/registerCapability" || method == "client/unregisterCapability";
        let timed = method != "window/showMessageRequest" && method != "window/showDocument";
        let p = if reg {
            msg["params"].clone()
        } else {
            Value::Null
        };
        self.send_callback(id, msg, timed, Callback::Server(orig, method, p));
    }
    fn send_callback(&mut self, id: Id, mut msg: Value, timed: bool, cb: Callback) {
        self.next += 1;
        let k = format!("callback/{}/{}", self.gid, self.next);
        msg["id"] = json!(k);
        self.out(id).send(msg);
        let lim = timed.then(|| Instant::now() + CALLBACK_LIMIT);
        self.callbacks.insert(k, (id, lim, cb));
    }
    fn callback_reply(&mut self, id: Id, mut msg: Value) {
        let Some(k) = msg["id"].as_str() else { return };
        if self.callbacks.get(k).is_none_or(|c| c.0 != id) {
            return;
        }
        match self.callbacks.remove(k).unwrap().2 {
            Callback::Server(orig, method, params) => {
                if !params.is_null() && msg["error"].is_null() && msg.get("result").is_some() {
                    self.register(&method, &params);
                    let n = json!({"jsonrpc":"2.0","id":format!("notice/{k}"),"method":method,"params":params});
                    for (&o, p) in &mut self.peers {
                        if o != id && p.ready && !p.shutdown {
                            p.out.send(n.clone());
                        }
                    }
                }
                msg["id"] = orig;
                self.out.send(msg);
            }
            Callback::Edit(reply, files, _guard) => {
                let res = if msg["result"]["applied"] == true {
                    Ok(json!({"applied":true,"via":"editor","files":files}))
                } else {
                    let a = msg["result"]["failureReason"].as_str();
                    let b = msg["error"]["message"].as_str();
                    let why = a.or(b).unwrap_or("edit declined");
                    Err(format!("workspace/applyEdit: {why}").into())
                };
                _ = reply.send(res);
            }
        }
    }
    fn unavailable(&mut self, id: Value, method: &str) {
        let r = match method {
            "workspace/applyEdit" => {
                json!({"jsonrpc":"2.0","id":id,"result":{"applied":false,"failureReason":"No unambiguous responsive editor"}})
            }
            "window/showMessageRequest" => response(id, Value::Null),
            "window/showDocument" => response(id, json!({"success":false})),
            _ => error(id, -32800, "no editor available or callback timed out"),
        };
        self.out.send(r);
    }
    fn fail_callbacks(&mut self, fail: impl Fn(Id, Option<Instant>) -> bool) {
        let f = |_: &String, v: &mut (Id, Option<Instant>, Callback)| fail(v.0, v.1);
        for (key, (id, _, cb)) in self.callbacks.extract_if(f).collect::<Vec<_>>() {
            self.out(id).notify("$/cancelRequest", json!({"id":key}));
            match cb {
                Callback::Server(n, m, _) => self.unavailable(n, &m),
                Callback::Edit(reply, ..) => _ = reply.send(Err(UNKNOWN.into())),
            }
        }
    }
    pub fn apply_edit(&mut self, id: Id, mut e: Value, fs: Vec<String>, g: Guard) -> Wait<Value> {
        let p = &self.peers[&id];
        rewrite(p, &mut e);
        if p.params["capabilities"]["workspace"]["workspaceEdit"]["documentChanges"] != true {
            let mut cs = serde_json::Map::new();
            for c in array(&e["documentChanges"]) {
                let u = c["textDocument"]["uri"].as_str().unwrap().into();
                cs.insert(u, c["edits"].clone());
            }
            e = json!({"changes":cs});
        }
        let (reply, rx) = oneshot::channel();
        let p = json!({"label":"structured-tools","edit":e});
        let m = notification("workspace/applyEdit", p);
        self.send_callback(id, m, true, Callback::Edit(reply, fs, g));
        rx
    }
    // Name the server and keep its own words. The next step is usually there.
    pub fn failed(&self, why: &str) -> String {
        let server = self.server_name().unwrap_or("language server");
        let why: String = why.split_whitespace().collect::<Vec<_>>().join(" ");
        format!(
            "{server} failed to start: {}",
            why.chars().take(400).collect::<String>()
        )
    }
    pub fn stopped(&mut self, reason: &str) {
        if !self.headless() {
            self.bump(None);
        }
        self.fail_callbacks(|_, _| true);
        self.waiting
            .drain(..)
            .for_each(|w| _ = w.1.send(Err(reason.into())));
        self.reads
            .drain()
            .for_each(|(_, r)| _ = r.reply.send(Err(reason.into())));
    }
    pub fn prepare(&mut self, source: Source, outline: bool) -> Wait<Source> {
        self.last_used = Instant::now();
        self.keep_warm |= !self.private;
        let (reply, rx) = oneshot::channel();
        let deadline = source
            .deadline
            .unwrap_or_else(|| self.last_used + request_limit());
        self.waiting.push(Waiter(source, reply, outline, deadline));
        self.flush();
        rx
    }
    pub fn flush(&mut self) {
        if self.waiting.is_empty() {
            return;
        }
        let (now, enc, ready) = (Instant::now(), self.encoding(), self.initialized);
        let (warm, indexing) = self.warmup.map_or((true, false), |(t, i)| (t <= now, i));
        self.waiting.retain(|w| !w.1.is_closed());
        let revisions = self.revisions.lock().unwrap();
        let take = |w: &mut Waiter| now >= w.3 || ready && (warm || w.2);
        for Waiter(mut src, reply, outline, deadline) in self.waiting.extract_if(.., take) {
            let res = if !ready {
                Err("language server initialization timed out".into())
            } else if indexing && !outline {
                Err(INDEXING.into())
            } else if now >= deadline {
                Err("language server warmup timed out".into())
            } else if !revisions.valid(src.revision, Some(&src.uri)) {
                Err(CHANGED.into())
            } else if self.temporary.get(&src.uri).is_some_and(|t| *t != src.text) {
                Err("file changed during another query, retry".into())
            } else {
                src.encoding = enc;
                Ok(src)
            };
            _ = reply.send(res);
        }
    }
    pub fn query(&mut self, mut q: Query) -> Wait<(Value, i64)> {
        let (reply, rx) = oneshot::channel();
        self.last_used = Instant::now();
        let (uri, rev) = (q.source.uri, q.source.revision);
        let d = q.method.strip_prefix("textDocument/");
        let single = !uri.is_empty() && d.is_some_and(|m| DOC_OPS.split(',').any(|s| s == m));
        let lim = self.last_used + q.timeout.unwrap_or_else(request_limit);
        let dl = q.source.deadline.map_or(lim, |d| d.min(lim));
        let bad = self.transitioning() || !self.valid(rev, single.then_some(uri.as_str()));
        if bad || dl <= self.last_used {
            let e = bad.then_some(CHANGED);
            _ = reply.send(Err(e.unwrap_or("language server request timed out").into()));
            return rx;
        }
        self.next += 1;
        let id = self.next;
        if !uri.is_empty() {
            if let Some(doc) = self.peers.values().find_map(|p| p.open.get(&uri)) {
                if q.params["textDocument"].is_object() {
                    q.params["textDocument"]["uri"] = doc["uri"].clone();
                }
            } else if let Some(temp) = self.temporary.get(&uri) {
                if *temp != q.source.text {
                    _ = reply.send(Err("file changed during another query, retry".into()));
                    return rx;
                }
            } else {
                let p = json!({"textDocument":{"uri":uri,"languageId":q.source.language_id,
                    "version":id,"text":q.source.text.as_str()}});
                self.out.notify("textDocument/didOpen", p);
                self.versions.insert(uri.clone(), json!(id));
                self.temporary.insert(uri.clone(), q.source.text);
            }
        }
        let ver = self.versions.get(&uri).and_then(Value::as_i64).unwrap_or(0);
        let prov = &self.result.as_ref().unwrap()["capabilities"]["diagnosticProvider"];
        let push = q.method == "textDocument/diagnostic" && !prov.is_object() && prov != true;
        let fresh = (push && q.fresh_diagnostics && self.temporary.contains_key(&uri))
            .then_some(self.last_used);
        let r = Read {
            reply,
            rev,
            uri: uri.clone(),
            ver,
            deadline: dl,
            single,
            push,
            fresh,
            cold_typescript: fresh.is_some()
                && self.started.elapsed() < Duration::from_secs(5)
                && dl.saturating_duration_since(self.last_used) >= Duration::from_secs(2)
                && self.server_name() == Some("typescript-language-server"),
            empty_at: None,
        };
        self.reads.insert(id, r);
        if !push {
            let m = json!({"jsonrpc":"2.0","id":id,"method":q.method,"params":q.params});
            self.out.send(m);
        } else if let Some((published, d)) = self.diagnostics.get(&uri)
            && q.diagnostics_since.is_none_or(|rev| *published >= rev)
            && self.reads.get_mut(&id).unwrap().accepts(&d["params"])
        {
            self.finish(id, Ok(d["params"]["diagnostics"].clone()));
        }
        rx
    }
    fn finish(&mut self, id: Id, result: Result<Value>) {
        let Read {
            reply,
            rev,
            uri,
            ver,
            single,
            ..
        } = self.reads.remove(&id).unwrap();
        self.last_used = Instant::now();
        let ok = self.valid(rev, single.then_some(uri.as_str()));
        let out = ok.then(|| result.map(|v| (v, ver)));
        _ = reply.send(out.unwrap_or_else(|| Err(CHANGED.into())));
        if !self.reads.values().any(|q| q.uri == uri) && self.temporary.remove(&uri).is_some() {
            self.close(&uri, &json!(uri));
        }
    }
    fn cancel(&mut self, pred: impl Fn(&Read) -> bool) {
        let f = |(&id, r): (&Id, &Read)| pred(r).then_some(id);
        for id in self.reads.iter().filter_map(f).collect::<Vec<_>>() {
            let err = if self.reads[&id].push {
                "server did not publish diagnostics before timeout"
            } else {
                self.out.notify("$/cancelRequest", json!({"id":id}));
                "language server request timed out"
            };
            self.finish(id, Err(err.into()));
        }
    }
    fn release(&mut self, key: &str) {
        if self.temporary.contains_key(key) {
            self.cancel(|r| r.uri == key);
        }
    }
    pub fn notify_watched_files(&mut self, files: &[String]) {
        files.iter().for_each(|u| self.release(u));
        self.refresh_files(files);
    }
    pub fn refresh_files(&mut self, files: &[String]) {
        if !self.headless() || !self.initialized {
            return;
        }
        let ok = |u: &String| {
            !self.temporary.contains_key(u) && local(&json!(u)).is_some_and(|p| self.covers(&p))
        };
        let f = |u: &String| ok(u).then(|| json!({"uri":u,"type":2}));
        let cs: Vec<_> = files.iter().filter_map(f).collect();
        if !cs.is_empty() {
            self.last_used = Instant::now();
            self.out
                .notify("workspace/didChangeWatchedFiles", json!({"changes":cs}));
        }
    }
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        self.flush();
        self.cancel(|r| r.reply.is_closed() || now >= r.deadline);
        let settled = self
            .reads
            .iter()
            .filter_map(|(&id, r)| r.empty_at.is_some_and(|at| now >= at).then_some(id))
            .collect::<Vec<_>>();
        for id in settled {
            self.finish(id, Ok(json!([])));
        }
        self.fail_callbacks(|_, d| d.is_some_and(|t| now >= t));
        let exp = |_: &Id, r: &mut Pending| r.4.is_some_and(|t| t.elapsed().as_secs() >= 300);
        for (n, r) in self.requests.extract_if(.., exp) {
            let err = error(r.1, -32800, "request cancelled and server did not respond");
            self.peers.get_mut(&r.0).unwrap().out.send(err);
            self.tokens.retain(|_, (req, ..)| *req != n);
        }
        self.tokens.retain(|_, t| t.3.is_none_or(|a| now < a));
        let f = |(&id, p): (&Id, &Peer)| (p.out.3 || p.out.0.is_closed()).then_some(id);
        let stale: Vec<_> = self.peers.iter().filter_map(f).collect();
        stale.into_iter().for_each(|id| _ = self.detach(id));
        let idle_lim = limit("STRUCTURED_TOOLS_LSP_IDLE_SECS", 600, u64::MAX);
        self.keep_warm &= !(self.idle() && self.last_used.elapsed() >= idle_lim);
        !self.out.3
            && (self.initialized
                || self.started.elapsed() < request_limit().max(Duration::from_secs(90)))
            && (!self.headless() || self.keep_warm && !self.private)
    }
}

fn edit_uris(edit: &Value) -> Vec<&str> {
    let mut out = vec![];
    if let Some(m) = edit["changes"].as_object() {
        out.extend(m.keys().map(String::as_str));
    }
    for c in array(&edit["documentChanges"]) {
        out.extend(c["textDocument"]["uri"].as_str());
        for k in ["uri", "oldUri", "newUri"] {
            out.extend(c[k].as_str());
        }
    }
    out
}
fn rewrite(p: &Peer, edit: &mut Value) {
    let cs = edit
        .get_mut("documentChanges")
        .and_then(Value::as_array_mut);
    for c in cs.into_iter().flatten() {
        if let Some(doc) = c.get_mut("textDocument")
            && let Some(old) = doc["uri"].as_str().and_then(|u| p.open.get(&p.key(u)))
        {
            (doc["uri"], doc["version"]) = (old["uri"].clone(), old["version"].clone());
        }
    }
}
fn update(buf: &mut Value, changes: &Value, enc: PositionEncoding, synced: bool) -> Option<()> {
    let Value::String(t) = buf else { return None };
    let cs = changes.as_array()?;
    let full = cs.iter().rposition(|c| c.get("range").is_none());
    for c in &cs[full.or_else(|| synced.then_some(0))?..] {
        let rep = c["text"].as_str()?;
        if let Some(r) = c.get("range") {
            let (a, b) = (enc.offset(t, &r["start"])?, enc.offset(t, &r["end"])?);
            t.get(a..b)?;
            t.replace_range(a..b, rep);
        } else {
            *t = rep.to_owned();
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const URI: &str = "file:///x.rs";
    fn next(rx: &mut Inbox) -> Value {
        serde_json::from_slice(&rx.try_recv().unwrap().0).unwrap()
    }
    fn group(ready: bool) -> (Group, Inbox, Inbox) {
        let ((out, up), (tx, rx)) = (Out::new(2048), Out::new(2048));
        let mut g = Group::new(1, out, vec!["lsp".into()], 1, ".".into(), Arc::default());
        let mut peer = Peer::new(tx, mpsc::channel(1).0, json!(1), json!({}));
        peer.ready = ready;
        g.attach(7, peer, false);
        g.result = ready.then(|| json!({}));
        g.initialized = ready;
        (g, up, rx)
    }
    fn open(text: &str) -> Value {
        json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":URI,"text":text,"version":2}}})
    }
    fn change(changes: Value) -> Value {
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":URI,"version":3},"contentChanges":changes}})
    }
    fn source(g: &Group, deadline: Option<Instant>) -> Source {
        Source {
            server_name: "test".into(),
            language_id: "rust".into(),
            uri: URI.into(),
            text: Arc::default(),
            group: g.gid,
            revision: g.rev(),
            encoding: PositionEncoding::Utf16,
            deadline,
        }
    }
    #[test]
    fn desync_and_replay() {
        use PositionEncoding::*;
        let (mut g, mut up, _rx) = group(true);
        g.client(7, open("old"));
        g.client(7, open("new"));
        for m in ["didOpen", "didClose", "didOpen"] {
            assert_eq!(next(&mut up)["method"], format!("textDocument/{m}"));
        }
        let bad = json!({"range":{},"text":"oops"});
        g.client(7, change(json!([bad])));
        assert!(g.peers[&7].desynced.contains(URI));
        g.client(7, change(json!([bad,{"text":"fixed"}])));
        let peer = g.migrate(7, change(json!([{"text":"latest"}])));
        assert!(peer.desynced.is_empty());
        g.result = None;
        g.attach(7, peer, false);
        assert!(g.transitioning() && g.peers[&7].open[URI]["text"] == "fixed");
        g.reply(json!({"id":0,"result":{}}));
        assert!(!g.transitioning() && g.peers[&7].open[URI]["text"] == "latest");
        for (enc, col) in [(Utf8, 4), (Utf16, 2), (Utf32, 1)] {
            let mut buf = json!("🦀!");
            let c = json!([{"text":"?","range":{"start":{"line":0,"character":col},"end":{"line":0,"character":col+1}}}]);
            update(&mut buf, &c, enc, true).unwrap();
            assert_eq!(buf, "🦀?");
        }
    }
    #[test]
    fn edits_validate_ownership_and_revision() {
        let (mut g, _up, mut rx) = group(true);
        g.client(7, open("old"));
        let e1 = json!({"changes":{(URI):[]}});
        let e2 = json!({"documentChanges":[{"textDocument":{"uri":URI,"version":null}}]});
        for edit in [e1, e2] {
            g.client(7, json!({"method":"textDocument/rename","id":9}));
            g.client(7, change(json!([{"text":"new"}])));
            g.reply(json!({"id":g.next,"result":edit}));
            assert_eq!(next(&mut rx)["error"]["code"], -32801);
        }
        let mut s = json!({"documentChanges":[{"textDocument":{"uri":URI,"version":3}}]});
        assert_eq!(g.translate_edits(7, &mut s, g.rev()), Some(false));
        s["documentChanges"][0]["textDocument"]["version"] = json!(4);
        assert_eq!(g.translate_edits(7, &mut s, g.rev()), Some(true));
        assert_eq!(s["documentChanges"][0]["textDocument"]["version"], 3);
        g.attach(8, group(true).0.detach(7), false);
        let mut res = json!({"documentChanges":[{"kind":"rename","oldUri":URI}]});
        assert_eq!(g.apply_target(&res).unwrap().0, 7);
        g.params = json!({"capabilities":{"workspace":{"applyEdit":true}}});
        assert!(g.apply_target(&res).is_none());
        assert_eq!(g.translate_edits(8, &mut res, g.rev()), Some(false));
    }
    #[test]
    fn progress_routing_and_callbacks() {
        assert!(validate_init(&json!({"method":"initialize","params":{},"id":null})).is_err());
        let (mut g, mut up, mut rx) = group(false);
        g.begin(json!({}), Some((7, json!("init"))));
        let token = next(&mut up)["params"]["workDoneToken"].take();
        let c = json!({"method":"window/workDoneProgress/cancel","params":{"token":"init"}});
        g.client(7, c);
        assert_eq!(next(&mut up)["params"]["token"], token);
        g.reply(json!({"id":0,"result":{}}));
        g.client(7, json!({"method":"initialized"}));
        let _ = (next(&mut rx), next(&mut up));
        for (key, exp) in [(token, "init"), (json!("mux/server"), "mux/server")] {
            g.server(json!({"method":"$/progress","params":{"token":key,"value":{"kind":"end"}}}));
            assert_eq!(next(&mut rx)["params"]["token"], exp);
        }
        let reg = json!({"id":3,"method":"client/registerCapability","params":{"registrations":[{"id":"r"}]}});
        g.server(reg.clone());
        assert!(g.registrations.is_empty());
        g.client(7, error(next(&mut rx)["id"].take(), -1, "failed"));
        assert!(g.registrations.is_empty());
        g.server(reg.clone());
        g.client(7, response(next(&mut rx)["id"].take(), Value::Null));
        assert!(g.registrations.contains_key("r"));
        for m in ["showMessageRequest", "showDocument"] {
            g.server(json!({"id":m,"method":format!("window/{m}")}));
        }
        g.server(json!({"id":1,"method":"workspace/configuration"}));
        assert_eq!(g.callbacks.values().filter(|c| c.1.is_none()).count(), 2);
        g.client(7, json!({"method":"shutdown","id":0}));
        assert!(g.callbacks.is_empty());
        let rev = g.rev();
        g.client(7, open("ignored"));
        assert_eq!(g.rev(), rev);
        g.detach(7);
        g.registrations.clear();
        g.server(reg);
        assert!(g.registrations.contains_key("r"));
    }
    #[test]
    fn indexing_deadlines_and_cross_group_staleness() {
        let (mut g, _up, _rx) = group(false);
        g.detach(7);
        let mut exp = g.prepare(source(&g, Some(Instant::now())), false);
        assert!(exp.try_recv().unwrap().is_err());
        let mut out = g.prepare(source(&g, None), true);
        let mut sem = g.prepare(source(&g, None), false);
        g.reply(json!({"id":0,"result":{"serverInfo":{"name":"rust-analyzer"}}}));
        g.server(json!({"method":"experimental/serverStatus","params":{"quiescent":false}}));
        assert!(out.try_recv().unwrap().is_ok() && sem.try_recv().is_err());
        g.warmup = Some((Instant::now(), true));
        g.flush();
        assert!(sem.try_recv().unwrap().is_err());
        let status = |ready| json!({"method":"experimental/serverStatus","params":{"quiescent":ready,"health":"ok"}});
        g.server(status(true));
        assert_eq!(g.status()["indexing"], false);
        g.server(status(false));
        let mut retry = g.prepare(source(&g, None), false);
        let deadline = g.warmup;
        g.server(status(false));
        assert_eq!(g.warmup, deadline);
        assert!(retry.try_recv().is_err());
        assert_eq!(g.status()["indexing"], true);
        g.server(status(true));
        assert!(retry.try_recv().unwrap().is_ok());
        let (mut other, ..) = group(true);
        other.revisions = g.revisions.clone();
        let mut rx = g.query(Query {
            method: "textDocument/hover",
            params: json!({}),
            source: source(&g, None),
            timeout: None,
            fresh_diagnostics: false,
            diagnostics_since: None,
        });
        other.client(7, open("changed"));
        g.reply(json!({"id":g.next,"result":"stale"}));
        assert_eq!(rx.try_recv().unwrap().unwrap_err().to_string(), CHANGED);
        g.last_used -= Duration::from_secs(700);
        assert!(!g.tick());
    }
    #[test]
    fn versionless_feedback_waits_for_semantic_results() {
        let (mut g, _up, _rx) = group(true);
        let push = |rows: Value| json!({"method":"textDocument/publishDiagnostics","params":{"uri":URI,"diagnostics":rows}});
        for findings in [json!([{"message":"type mismatch"}]), json!([])] {
            let mut query = source(&g, None).query("textDocument/diagnostic", json!({}), None);
            query.fresh_diagnostics = true;
            let mut reply = g.query(query);
            let id = g.next;
            g.server(push(json!([])));
            assert!(g.reads[&id].empty_at.is_none());
            g.reads.get_mut(&id).unwrap().fresh = Some(Instant::now() - Duration::from_secs(1));
            g.server(push(json!([])));
            assert!(g.reads[&id].empty_at.is_some());
            assert!(reply.try_recv().is_err());
            if findings == json!([]) {
                g.reads.get_mut(&id).unwrap().empty_at = Some(Instant::now());
                g.tick();
            } else {
                g.server(push(findings.clone()));
            }
            assert_eq!(reply.try_recv().unwrap().unwrap().0, findings);
            assert!(g.temporary.is_empty());
        }
    }

    #[test]
    fn cold_typescript_waits_for_type_errors_after_empty_syntax_report() {
        let (mut g, _up, _rx) = group(true);
        g.name = Some("typescript-language-server".into());
        let mut query = source(&g, None).query(
            "textDocument/diagnostic",
            json!({}),
            Some(Duration::from_secs(10)),
        );
        query.fresh_diagnostics = true;
        let mut reply = g.query(query);
        let id = g.next;
        let now = Instant::now();
        g.reads.get_mut(&id).unwrap().fresh = Some(now - Duration::from_millis(350));
        let push = |rows: Value| json!({"method":"textDocument/publishDiagnostics","params":{"uri":URI,"diagnostics":rows}});
        g.server(push(json!([])));
        assert!(g.reads[&id].empty_at.unwrap() >= now + Duration::from_millis(500));
        let errors = json!([{"message":"type mismatch"}]);
        g.server(push(errors.clone()));
        assert_eq!(reply.try_recv().unwrap().unwrap().0, errors);
    }

    #[test]
    fn queue_and_request_limits() {
        let (mut g, mut up, mut rx) = group(true);
        (0..=1024).for_each(|id| g.client(7, json!({"id":id,"method":"test"})));
        assert_eq!(next(&mut rx)["error"]["code"], -32803);
        (1..=1024).for_each(|id| assert_eq!(next(&mut up)["id"], id));
        g.client(7, json!({"method":"$/cancelRequest","params":{"id":0}}));
        g.requests.get_mut(&1).unwrap().4 = Some(Instant::now() - Duration::from_secs(301));
        assert!(g.tick());
        assert_eq!(next(&mut rx)["error"]["code"], -32800);
        for id in 0..270 {
            g.server(json!({"method":"test","params":id}));
        }
        (0..270).for_each(|id| assert_eq!(next(&mut rx)["params"], id));
        let (mut out, _rx) = Out::new(2);
        out.1 = Arc::new(tokio::sync::Semaphore::new(3));
        (0..2).for_each(|_| out.push(vec![0; 2]));
        assert!(out.3);
    }
}
