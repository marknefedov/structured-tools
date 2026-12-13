mod agent;
use super::{Id, Out, StderrOut};
use crate::{
    error,
    lsp::{PositionEncoding, file_path, uri_key},
};
use agent::Agent;
pub(super) use agent::is_single_file_read;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::error::TrySendError;

pub(super) struct OpenDoc {
    pub msg: Value,
    pub synced: bool,
}

pub(super) enum OpenDocument<'a> {
    Synced(&'a Value),
    Unsynced,
}

pub(super) struct Peer {
    out: Out,
    stderr: StderrOut,
    overflow: VecDeque<Value>,
    pub init_id: Value,
    pub init_params: Value,
    ready: bool,
    shutdown: bool,
    open: BTreeMap<String, OpenDoc>,
    raw_to_key: HashMap<String, String>,
    desynced: HashSet<String>,
    queued: Vec<Value>,
    queued_limit: usize,
    pending_warnings: Vec<String>,
    sent_warnings: HashSet<String>,
    stalled: bool,
}

impl Peer {
    pub fn new(out: Out, stderr: StderrOut, init_id: Value, init_params: Value) -> Self {
        Self {
            out,
            stderr,
            overflow: VecDeque::new(),
            init_id,
            init_params,
            ready: false,
            shutdown: false,
            open: BTreeMap::new(),
            raw_to_key: HashMap::new(),
            desynced: HashSet::new(),
            queued: vec![],
            queued_limit: DEFAULT_PRE_INIT_QUEUE_LIMIT,
            pending_warnings: vec![],
            sent_warnings: HashSet::new(),
            stalled: false,
        }
    }
    fn key_for(&self, raw_uri: &str) -> String {
        self.raw_to_key
            .get(raw_uri)
            .cloned()
            .unwrap_or_else(|| uri_key(raw_uri))
    }
    pub fn drain_overflow(&mut self) {
        while let Some(msg) = self.overflow.pop_front() {
            match self.out.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(msg)) => {
                    self.overflow.push_front(msg);
                    break;
                }
                Err(TrySendError::Closed(_)) => {
                    self.stalled = true;
                    break;
                }
            }
        }
    }
    pub fn send(&mut self, msg: Value) {
        if self.stalled {
            return;
        }
        self.drain_overflow();
        if self.overflow.is_empty() {
            match self.out.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(msg)) => self.overflow.push_back(msg),
                Err(TrySendError::Closed(_)) => self.stalled = true,
            }
        } else {
            self.overflow.push_back(msg);
        }
    }
    pub fn send_stderr(&self, chunk: &Arc<Vec<u8>>) {
        if !self.shutdown && !self.stalled {
            let _ = self.stderr.try_send(Arc::clone(chunk));
        }
    }
    pub fn has_unsynced(&self) -> bool {
        !self.desynced.is_empty() || self.open.values().any(|doc| !doc.synced)
    }
    fn replay(&mut self, config: Option<Value>, msg: Value) {
        self.raw_to_key.clear();
        self.queued.extend(config);
        self.queued
            .extend(std::mem::take(&mut self.open).into_values().map(|d| d.msg));
        self.queued.push(msg);
        self.queued_limit = self
            .queued_limit
            .max(self.queued.len() + DEFAULT_PRE_INIT_QUEUE_LIMIT);
    }
}

struct Pending {
    client: Id,
    original: Value,
    method: String,
    tokens: Vec<(Value, Value)>,
    cancelled_at: Option<Instant>,
}

struct Callback {
    client: Id,
    original: Value,
    method: String,
    deadline: Option<Instant>,
}

fn is_interactive_callback(method: &str) -> bool {
    matches!(method, "window/showMessageRequest" | "window/showDocument")
}

const SOLE_PEER_OVERFLOW_LIMIT: usize = 8192;
const SHARED_PEER_OVERFLOW_LIMIT: usize = 1024;
const UPSTREAM_OVERFLOW_LIMIT: usize = 8192;
const DEFAULT_PRE_INIT_QUEUE_LIMIT: usize = 256;
const MAX_PENDING_PER_PEER: usize = 1024;
const CANCELLED_PENDING_TTL: Duration = Duration::from_secs(300);

pub(super) struct Group {
    pub gid: Id,
    pub command: Vec<OsString>,
    pub pid: u32,
    pub workspace_root: PathBuf,
    pub private: bool,
    pub seen_languages: BTreeMap<String, String>,
    pub agent: Agent,
    pub upstream_params: Value,
    out: Out,
    out_overflow: VecDeque<Value>,
    out_waiting: Arc<AtomicBool>,
    peers: BTreeMap<Id, Peer>,
    initialized: bool,
    init_progress: Option<(Id, Value, Value)>,
    result: Option<Value>,
    configuration: Option<Value>,
    next: Id,
    requests: BTreeMap<Id, Pending>,
    callbacks: HashMap<String, Callback>,
    registrations: BTreeMap<String, Value>,
    versions: HashMap<String, Value>,
    diagnostics: HashMap<String, Value>,
    failed: bool,
    started: Instant,
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}
fn response(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub(super) struct GroupSpec {
    pub command: Vec<OsString>,
    pub pid: u32,
    pub params: Value,
    pub private: bool,
    pub workspace_root: PathBuf,
    pub init_token: Option<(Id, Value)>,
}

impl Group {
    pub fn new(gid: Id, out: Out, spec: GroupSpec) -> Self {
        let mut wire_params = spec.params.clone();
        let init_progress = spec.init_token.map(|(peer_id, original)| {
            let upstream = json!(format!("mux/{gid}/0/workDoneToken"));
            if let Some(obj) = wire_params.as_object_mut() {
                obj.insert("workDoneToken".into(), upstream.clone());
            }
            (peer_id, upstream, original)
        });
        let mut group = Self {
            gid,
            command: spec.command,
            pid: spec.pid,
            workspace_root: spec.workspace_root,
            seen_languages: BTreeMap::new(),
            agent: Agent::default(),
            upstream_params: spec.params,
            out,
            out_overflow: VecDeque::new(),
            out_waiting: Arc::new(AtomicBool::new(false)),
            private: spec.private,
            initialized: false,
            init_progress,
            peers: BTreeMap::new(),
            result: None,
            configuration: None,
            next: 0,
            requests: BTreeMap::new(),
            callbacks: HashMap::new(),
            registrations: BTreeMap::new(),
            versions: HashMap::new(),
            diagnostics: HashMap::new(),
            failed: false,
            started: Instant::now(),
        };
        group.upstream(json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":wire_params}));
        group
    }

    pub fn out_waiting(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.out_waiting)
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn peer_params(&self, id: Id) -> Value {
        self.peers
            .get(&id)
            .map(|p| p.init_params.clone())
            .unwrap_or_else(|| self.upstream_params.clone())
    }

    pub fn drain_upstream(&mut self) {
        while let Some(msg) = self.out_overflow.pop_front() {
            match self.out.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(msg)) => {
                    self.out_overflow.push_front(msg);
                    self.out_waiting.store(true, Ordering::Release);
                    return;
                }
                Err(TrySendError::Closed(_)) => {
                    self.failed = true;
                    return;
                }
            }
        }
        self.out_waiting.store(false, Ordering::Release);
    }

    fn upstream(&mut self, msg: Value) {
        if self.failed {
            return;
        }
        self.drain_upstream();
        if self.out_overflow.is_empty() {
            match self.out.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(msg)) => {
                    self.out_overflow.push_back(msg);
                    self.out_waiting.store(true, Ordering::Release);
                }
                Err(TrySendError::Closed(_)) => self.failed = true,
            }
        } else if self.out_overflow.len() < UPSTREAM_OVERFLOW_LIMIT {
            self.out_overflow.push_back(msg);
            self.out_waiting.store(true, Ordering::Release);
        } else {
            self.failed = true;
        }
    }

    pub fn alive(&mut self) -> bool {
        self.drain_upstream();
        let limit = if self.peers.len() <= 1 {
            SOLE_PEER_OVERFLOW_LIMIT
        } else {
            SHARED_PEER_OVERFLOW_LIMIT
        };
        let mut stale = vec![];
        for (&id, peer) in &mut self.peers {
            peer.drain_overflow();
            if peer.overflow.len() > limit {
                peer.stalled = true;
            }
            if peer.stalled {
                stale.push(id);
            }
        }
        for id in stale {
            self.detach(id);
        }
        !self.failed && (!self.peers.is_empty() || (self.agent.keep_warm && !self.private))
    }

    pub fn has(&self, id: Id) -> bool {
        self.peers.contains_key(&id)
    }

    pub fn has_unsynced(&self, id: Id) -> bool {
        self.peers.get(&id).is_some_and(Peer::has_unsynced)
    }

    pub fn stderr(&self, chunk: Arc<Vec<u8>>) {
        for peer in self.peers.values() {
            peer.send_stderr(&chunk);
        }
    }

    pub fn has_result(&self) -> bool {
        self.result.is_some()
    }

    pub fn warn(&mut self, msg: String) {
        for peer in self.peers.values_mut() {
            if peer.shutdown || !peer.sent_warnings.insert(msg.clone()) {
                continue;
            }
            if peer.ready {
                peer.send(notification(
                    "window/showMessage",
                    json!({"type": 2, "message": msg}),
                ));
            } else {
                peer.pending_warnings.push(msg.clone());
            }
        }
    }

    pub fn attach(&mut self, id: Id, mut peer: Peer) {
        self.bump_global_revision();
        self.touch();
        if let Some(result) = &self.result {
            peer.send(response(peer.init_id.clone(), result.clone()));
        }
        self.peers.insert(id, peer);
    }

    fn other_open(&self, id: Id, uri: &str) -> Option<&OpenDoc> {
        self.peers
            .iter()
            .filter(|(other, _)| **other != id)
            .find_map(|(_, p)| p.open.get(uri))
    }

    fn other_desynced(&self, id: Id, uri: &str) -> bool {
        self.peers
            .iter()
            .filter(|(other, _)| **other != id)
            .any(|(_, p)| p.desynced.contains(uri))
    }

    pub fn must_split(&mut self, id: Id, msg: &Value) -> bool {
        if self.private || !self.peers[&id].ready {
            return false;
        }
        let doc = &msg["params"]["textDocument"];
        let diverged = match msg["method"].as_str().unwrap_or_default() {
            "textDocument/didOpen" => doc["uri"].as_str().is_some_and(|uri| {
                let key = uri_key(uri);
                self.other_desynced(id, &key)
                    || self.other_open(id, &key).is_some_and(|other| {
                        !other.synced || {
                            let old = &other.msg["params"]["textDocument"];
                            old["uri"] != doc["uri"]
                                || old["text"] != doc["text"]
                                || old["languageId"] != doc["languageId"]
                        }
                    })
            }),
            "textDocument/didChange" => doc["uri"].as_str().is_some_and(|uri| {
                let key = self.peers[&id].key_for(uri);
                self.other_desynced(id, &key) || self.other_open(id, &key).is_some()
            }),
            "workspace/didChangeWorkspaceFolders" => true,
            "workspace/didChangeConfiguration" => {
                self.configuration.as_ref().is_some_and(|c| c != msg)
            }
            _ => false,
        };
        if diverged && self.peers.len() == 1 {
            self.private = true;
            return false;
        }
        diverged
    }

    fn close(&mut self, key: &str, uri: &Value) {
        self.versions.remove(key);
        self.diagnostics.remove(key);
        self.upstream(notification(
            "textDocument/didClose",
            json!({"textDocument":{"uri":uri}}),
        ));
    }

    pub fn migrate(&mut self, id: Id, msg: Value) -> Peer {
        if !self.registrations.is_empty() {
            let removed: Vec<_> = self
                .registrations
                .values()
                .map(|r| json!({"id":r["id"],"method":r["method"]}))
                .collect();
            self.notify_request(
                id,
                notification(
                    "client/unregisterCapability",
                    json!({"unregisterations":removed}),
                ),
            );
        }
        let mut peer = self.detach(id);
        peer.replay(self.configuration.clone(), msg);
        peer
    }

    pub fn detach(&mut self, id: Id) -> Peer {
        self.bump_global_revision();
        self.touch();
        if self
            .init_progress
            .as_ref()
            .is_some_and(|(peer_id, _, _)| *peer_id == id)
        {
            self.init_progress = None;
        }
        for (_, edit) in self.agent.edits.extract_if(|_, e| e.client == id) {
            let _ = edit.reply.send(Err(
                "editor disconnected, edit outcome unknown. Check before retrying".into(),
            ));
        }
        let mut peer = self.peers.remove(&id).unwrap();
        for (uri, open) in &peer.open {
            if self.other_open(id, uri).is_none() {
                self.close(uri, &open.msg["params"]["textDocument"]["uri"]);
            }
        }
        let cancel: Vec<_> = self
            .requests
            .extract_if(.., |_, r| r.client == id)
            .collect();
        for (n, pending) in cancel {
            self.upstream(notification("$/cancelRequest", json!({"id":n})));
            peer.send(error(pending.original, -32801, "editor session changed"));
        }
        self.fail_callbacks(|c| c.client == id);
        if self.peers.is_empty()
            && self.result.is_some()
            && !self.initialized
            && self.agent.keep_warm
        {
            self.agent_initialized();
            self.flush();
        }
        peer
    }

    pub fn expire(&mut self) {
        if !self.initialized && self.started.elapsed() > Duration::from_secs(90) {
            self.failed = true;
        }
        let now = Instant::now();
        self.fail_callbacks(|c| c.deadline.is_some_and(|deadline| now >= deadline));
        let stale_cancelled: Vec<_> = self
            .requests
            .extract_if(.., |_, r| {
                r.cancelled_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= CANCELLED_PENDING_TTL)
            })
            .collect();
        for (_, pending) in stale_cancelled {
            if let Some(peer) = self.peers.get_mut(&pending.client) {
                peer.send(error(
                    pending.original,
                    -32800,
                    "request cancelled and server did not respond",
                ));
            }
        }
        self.tick();
    }

    fn fail_callbacks(&mut self, predicate: impl Fn(&Callback) -> bool) {
        let expired: Vec<_> = self.callbacks.extract_if(|_, c| predicate(c)).collect();
        for (key, c) in expired {
            if let Some(p) = self.peers.get_mut(&c.client) {
                p.send(notification("$/cancelRequest", json!({"id":key})));
            }
            self.unavailable(c.original, &c.method);
        }
    }

    fn unavailable(&mut self, id: Value, method: &str) {
        let reply = match method {
            "workspace/applyEdit" => response(
                id,
                json!({"applied":false,"failureReason":"No unambiguous responsive editor"}),
            ),
            "window/showMessageRequest" => response(id, Value::Null),
            "window/showDocument" => response(id, json!({"success":false})),
            _ => error(id, -32800, "no editor available or callback timed out"),
        };
        self.upstream(reply);
    }

    fn initialize(&mut self) {
        self.initialized = true;
        self.upstream(notification("initialized", json!({})));
    }

    pub fn client(&mut self, id: Id, mut msg: Value) {
        let method = msg["method"].as_str().unwrap_or_default().to_owned();
        if method.is_empty() {
            if self.edit_reply(id, &msg) {
                return;
            }
            if let Some(key) = msg["id"].as_str()
                && self.callbacks.get(key).is_some_and(|c| c.client == id)
            {
                let c = self.callbacks.remove(key).unwrap();
                msg["id"] = c.original;
                self.upstream(msg);
            }
            return;
        }
        match method.as_str() {
            "textDocument/didOpen" => {
                if let Some(uri) = msg["params"]["textDocument"]["uri"].as_str() {
                    let key = uri_key(uri);
                    self.bump_doc_revision(&key);
                    self.release_agent_document(&key);
                } else {
                    self.bump_global_revision();
                }
            }
            "textDocument/didChange" | "textDocument/didClose" => {
                if let Some(uri) = msg["params"]["textDocument"]["uri"].as_str() {
                    let key = self.peers[&id].key_for(uri);
                    self.bump_doc_revision(&key);
                } else {
                    self.bump_global_revision();
                }
            }
            "workspace/didChangeConfiguration" | "workspace/didChangeWorkspaceFolders" => {
                self.bump_global_revision();
            }
            _ => (),
        }
        let peer = self.peers.get_mut(&id).unwrap();
        if method == "shutdown" {
            peer.shutdown = true;
            peer.send(response(msg["id"].take(), Value::Null));
            self.fail_callbacks(|c| c.client == id);
            return;
        }
        if peer.shutdown {
            return;
        }
        if self.result.is_none() {
            if method == "window/workDoneProgress/cancel"
                && let Some((peer_id, upstream, original)) = &self.init_progress
                && *peer_id == id
                && msg["params"]["token"] == *original
            {
                msg["params"]["token"] = upstream.clone();
                self.upstream(msg);
                return;
            }
            if peer.ready && peer.queued.len() < peer.queued_limit {
                peer.queued.push(msg);
            } else if let Some(id) = msg.get("id") {
                peer.send(error(id.clone(), -32002, "server not initialized"));
            } else if peer.ready {
                peer.stalled = true;
            }
            return;
        }
        match method.as_str() {
            "initialized" => {
                if peer.ready {
                    return;
                }
                peer.ready = true;
                if !self.initialized {
                    self.initialize();
                } else if !self.registrations.is_empty() {
                    let registrations: Vec<_> = self.registrations.values().collect();
                    let replay = notification(
                        "client/registerCapability",
                        json!({"registrations":registrations}),
                    );
                    self.notify_request(id, replay);
                }
                if let Some(peer) = self.peers.get_mut(&id) {
                    for msg in std::mem::take(&mut peer.pending_warnings) {
                        peer.send(notification(
                            "window/showMessage",
                            json!({"type": 2, "message": msg}),
                        ));
                    }
                }
                return;
            }
            "$/cancelRequest" => {
                if let Some((&n, pending)) = self
                    .requests
                    .iter_mut()
                    .find(|(_, r)| r.client == id && r.original == msg["params"]["id"])
                {
                    pending.cancelled_at.get_or_insert_with(Instant::now);
                    msg["params"]["id"] = json!(n);
                    self.upstream(msg);
                }
                return;
            }
            "window/workDoneProgress/cancel" => {
                if let Some((token, _)) = self
                    .requests
                    .values()
                    .filter(|r| r.client == id)
                    .flat_map(|r| &r.tokens)
                    .find(|(_, old)| *old == msg["params"]["token"])
                {
                    msg["params"]["token"] = token.clone();
                }
            }
            "workspace/didChangeWorkspaceFolders" => {
                let event = &msg["params"]["event"];
                let mut folders = self.upstream_params["workspaceFolders"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if let Some(removed) = event["removed"].as_array() {
                    folders.retain(|f| !removed.iter().any(|r| r["uri"] == f["uri"]));
                }
                if let Some(added) = event["added"].as_array() {
                    folders.extend(added.iter().cloned());
                }
                self.upstream_params["workspaceFolders"] = Value::Array(folders);
            }
            "workspace/didChangeConfiguration" => {
                if self.configuration.as_ref() == Some(&msg) {
                    return;
                }
                self.configuration = Some(msg.clone());
            }
            "textDocument/didOpen" => {
                let doc = &msg["params"]["textDocument"];
                let Some(raw_uri) = doc["uri"].as_str() else {
                    return;
                };
                if let Some(lang) = doc["languageId"].as_str().filter(|s| !s.is_empty())
                    && let Some(ext) = file_path(raw_uri).and_then(|p| {
                        p.extension()
                            .or_else(|| p.file_name())
                            .and_then(|s| s.to_str())
                            .map(str::to_ascii_lowercase)
                    })
                {
                    self.seen_languages.insert(ext, lang.to_owned());
                }
                let key = uri_key(raw_uri);
                peer.raw_to_key.insert(raw_uri.to_owned(), key.clone());
                peer.desynced.remove(&key);
                peer.open.insert(
                    key.clone(),
                    OpenDoc {
                        msg: msg.clone(),
                        synced: true,
                    },
                );
                if self.versions.contains_key(&key) {
                    if let Some(d) = self.diagnostics.get(&key) {
                        Self::diagnostic(peer, d.clone());
                    }
                    return;
                }
                self.versions.insert(key, doc["version"].clone());
            }
            "textDocument/didClose" => {
                let Some(raw_uri) = msg["params"]["textDocument"]["uri"].as_str() else {
                    return;
                };
                let key = peer
                    .raw_to_key
                    .remove(raw_uri)
                    .unwrap_or_else(|| uri_key(raw_uri));
                peer.desynced.remove(&key);
                let removed = peer.open.remove(&key).is_some();
                if peer.raw_to_key.len() > peer.open.len() {
                    peer.raw_to_key.retain(|_, v| v != &key);
                }
                if removed && self.other_open(id, &key).is_none() {
                    self.close(&key, &msg["params"]["textDocument"]["uri"]);
                }
                return;
            }
            "textDocument/didChange" => {
                let Some(raw_uri) = msg["params"]["textDocument"]["uri"].as_str() else {
                    return;
                };
                let uri = peer.key_for(raw_uri);
                let encoding = PositionEncoding::from_capabilities(self.result.as_ref());
                let changes = msg["params"]["contentChanges"].clone();
                let version = &mut msg["params"]["textDocument"]["version"];
                if let Some(open) = peer.open.get_mut(&uri) {
                    if open.synced {
                        if update(
                            &mut open.msg["params"]["textDocument"]["text"],
                            &changes,
                            encoding,
                        )
                        .is_none()
                        {
                            open.synced = false;
                        }
                    } else if let Some(restored) = recover_full_sync(&changes, encoding) {
                        open.msg["params"]["textDocument"]["text"] = Value::String(restored);
                        open.synced = true;
                    }
                    open.msg["params"]["textDocument"]["version"] = version.clone();
                } else {
                    peer.desynced.insert(uri.clone());
                }
                if let Some(old) = self.version(&uri)
                    && version.as_i64().is_some_and(|v| v <= old)
                {
                    *version = json!(old.saturating_add(1));
                }
                self.diagnostics.remove(&uri);
                self.versions.insert(uri, version.clone());
            }
            _ => (),
        }
        if msg.get("id").is_some() {
            if self.requests.values().filter(|r| r.client == id).count() >= MAX_PENDING_PER_PEER {
                let original = msg["id"].take();
                if let Some(peer) = self.peers.get_mut(&id) {
                    peer.send(error(original, -32803, "too many pending requests"));
                }
                return;
            }
            self.next += 1;
            let n = self.next;
            let original = msg["id"].take();
            msg["id"] = json!(n);
            let mut tokens = vec![];
            for key in ["workDoneToken", "partialResultToken"] {
                if !msg["params"][key].is_null() {
                    let token = json!(format!("mux/{}/{n}/{key}", self.gid));
                    tokens.push((token.clone(), msg["params"][key].take()));
                    msg["params"][key] = token;
                }
            }
            self.requests.insert(
                n,
                Pending {
                    client: id,
                    original,
                    method,
                    tokens,
                    cancelled_at: None,
                },
            );
        }
        self.upstream(msg);
    }

    fn diagnostic(peer: &mut Peer, mut msg: Value) {
        if let Some(uri) = msg["params"]["uri"].as_str() {
            let key = peer.key_for(uri);
            if let Some(open) = peer.open.get(&key) {
                let doc = &open.msg["params"]["textDocument"];
                msg["params"]["uri"] = doc["uri"].clone();
                if !msg["params"]["version"].is_null() {
                    msg["params"]["version"] = doc["version"].clone();
                }
            }
        }
        peer.send(msg);
    }

    pub fn server(&mut self, mut msg: Value) {
        let Some(method) = msg["method"].as_str() else {
            if msg["id"] == 0 {
                self.init_progress = None;
                if !msg["error"].is_null() {
                    for p in self.peers.values_mut() {
                        if !p.ready {
                            msg["id"] = p.init_id.clone();
                            p.send(msg.clone());
                        }
                    }
                    self.failed = true;
                    return;
                }
                self.result = Some(msg["result"].clone());
                self.agent_initialized();
                let mut replay = None;
                for (&id, p) in &mut self.peers {
                    if p.ready {
                        p.queued_limit = DEFAULT_PRE_INIT_QUEUE_LIMIT;
                        replay = Some((id, std::mem::take(&mut p.queued)));
                    } else {
                        p.send(response(p.init_id.clone(), msg["result"].clone()));
                    }
                }
                if let Some((id, queued)) = replay {
                    self.initialize();
                    for msg in queued {
                        self.client(id, msg);
                    }
                }
            } else if let Some(id) = msg["id"].as_u64()
                && self.agent_reply(id, &mut msg)
            {
                return;
            } else if let Some(id) = msg["id"].as_u64()
                && let Some(pending) = self.requests.remove(&id)
                && self.peers.contains_key(&pending.client)
            {
                let reply_id = pending.original;
                msg["id"] = reply_id.clone();
                if pending.method == "textDocument/codeAction"
                    && let Some(actions) = msg.get_mut("result").and_then(Value::as_array_mut)
                {
                    actions.retain_mut(|action| {
                        action
                            .get_mut("edit")
                            .is_none_or(|edit| self.translate_edits(pending.client, edit))
                    });
                } else if pending.method == "codeAction/resolve"
                    && let Some(edit) = msg.get_mut("result").and_then(|r| r.get_mut("edit"))
                {
                    if !self.translate_edits(pending.client, edit) {
                        msg = error(reply_id, -32801, "document version changed");
                    }
                } else if let Some(result) = msg.get_mut("result")
                    && !self.translate_edits(pending.client, result)
                {
                    msg = error(reply_id, -32801, "document version changed");
                }
                self.peers.get_mut(&pending.client).unwrap().send(msg);
            }
            return;
        };
        if msg.get("id").is_some() {
            self.callback(msg);
            return;
        }
        match method {
            "experimental/serverStatus" => {
                self.indexing(&msg);
                for peer in self.peers.values_mut().filter(|p| p.ready) {
                    peer.send(msg.clone());
                }
            }
            "$/cancelRequest" => {
                if let Some((key, c)) = self
                    .callbacks
                    .iter()
                    .find(|(_, c)| c.original == msg["params"]["id"])
                {
                    msg["params"]["id"] = json!(key);
                    self.peers.get_mut(&c.client).unwrap().send(msg);
                }
            }
            "$/progress"
                if msg["params"]["token"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("mux/")) =>
            {
                if let Some((peer_id, upstream, original)) = &self.init_progress
                    && *upstream == msg["params"]["token"]
                {
                    let peer_id = *peer_id;
                    msg["params"]["token"] = original.clone();
                    if let Some(peer) = self.peers.get_mut(&peer_id) {
                        peer.send(msg);
                    }
                    return;
                }
                for r in self.requests.values() {
                    if let Some((_, token)) =
                        r.tokens.iter().find(|(t, _)| *t == msg["params"]["token"])
                    {
                        msg["params"]["token"] = token.clone();
                        self.peers.get_mut(&r.client).unwrap().send(msg);
                        break;
                    }
                }
            }
            "textDocument/publishDiagnostics" => {
                let Some(uri) = msg["params"]["uri"].as_str() else {
                    return;
                };
                let uri = uri_key(uri);
                if let Some(version) = self.versions.get(&uri) {
                    if !msg["params"]["version"].is_null() && *version != msg["params"]["version"] {
                        return;
                    }
                    self.diagnostics.insert(uri.to_owned(), msg.clone());
                    self.deliver_diagnostics(&uri, &msg);
                }
                for peer in self.peers.values_mut().filter(|p| p.ready) {
                    Self::diagnostic(peer, msg.clone());
                }
            }
            _ => {
                for peer in self
                    .peers
                    .values_mut()
                    .filter(|p| p.ready || self.result.is_none())
                {
                    peer.send(msg.clone());
                }
            }
        }
    }

    /// Validate cross-peer ownership and translate upstream edit versions to the target peer's local versions.
    /// Returns false (without mutating `edit`) if any target URI is open or desynced in another peer,
    /// or if a non-null upstream version is stale for an open document.
    fn translate_edits(&self, client: Id, edit: &mut Value) -> bool {
        let Some(peer) = self.peers.get(&client) else {
            return false;
        };
        if let Some(changes) = edit.get("changes").and_then(Value::as_object) {
            for uri in changes.keys() {
                let key = uri_key(uri);
                if self.other_open(client, &key).is_some() || self.other_desynced(client, &key) {
                    return false;
                }
            }
        }
        if let Some(changes) = edit.get("documentChanges").and_then(Value::as_array) {
            for change in changes {
                if let Some(doc) = change.get("textDocument")
                    && let Some(uri) = doc["uri"].as_str()
                {
                    let key = uri_key(uri);
                    if self.other_open(client, &key).is_some() || self.other_desynced(client, &key)
                    {
                        return false;
                    }
                    if peer.open.contains_key(&key)
                        && !doc["version"].is_null()
                        && self.versions.get(&key) != Some(&doc["version"])
                    {
                        return false;
                    }
                }
                for field in ["uri", "oldUri", "newUri"] {
                    if let Some(uri) = change.get(field).and_then(Value::as_str) {
                        let key = uri_key(uri);
                        if self.other_open(client, &key).is_some()
                            || self.other_desynced(client, &key)
                        {
                            return false;
                        }
                    }
                }
            }
        }
        if let Some(changes) = edit
            .get_mut("documentChanges")
            .and_then(Value::as_array_mut)
        {
            for change in changes {
                let Some(doc) = change.get_mut("textDocument") else {
                    continue;
                };
                let Some(uri) = doc["uri"].as_str() else {
                    continue;
                };
                if let Some(open) = peer.open.get(&uri_key(uri)) {
                    doc["version"] = open.msg["params"]["textDocument"]["version"].clone();
                }
            }
        }
        true
    }

    fn peer_supports_callback(&self, peer: &Peer, method: &str) -> bool {
        let cap =
            |params: &Value, section: &str, key: &str| params["capabilities"][section][key] == true;
        match method {
            "workspace/configuration" => {
                !cap(&self.upstream_params, "workspace", "configuration")
                    || cap(&peer.init_params, "workspace", "configuration")
            }
            "workspace/workspaceFolders" => {
                !cap(&self.upstream_params, "workspace", "workspaceFolders")
                    || cap(&peer.init_params, "workspace", "workspaceFolders")
            }
            "workspace/applyEdit" => {
                !cap(&self.upstream_params, "workspace", "applyEdit")
                    || cap(&peer.init_params, "workspace", "applyEdit")
            }
            "window/workDoneProgress/create" => {
                !cap(&self.upstream_params, "window", "workDoneProgress")
                    || cap(&peer.init_params, "window", "workDoneProgress")
            }
            _ => true,
        }
    }

    fn notify_request(&mut self, id: Id, mut msg: Value) {
        self.next += 1;
        msg["id"] = json!(format!("notice/{}/{}", self.gid, self.next));
        self.peers.get_mut(&id).unwrap().send(msg);
    }

    fn apply_target(&self, msg: &Value) -> Option<Id> {
        let active = |id: Id| self.peers.get(&id).is_some_and(|p| p.ready && !p.shutdown);

        let edit = &msg["params"]["edit"];
        let uris = edit["changes"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys().map(String::as_str))
            .chain(
                edit["documentChanges"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["textDocument"]["uri"].as_str()),
            );

        let mut owner: Option<Id> = None;
        let mut saw_open = false;
        for uri in uris {
            let key = uri_key(uri);
            for (&id, p) in &self.peers {
                if p.open.contains_key(&key) || p.desynced.contains(&key) {
                    saw_open = true;
                    if owner.is_some_and(|other| other != id) {
                        return None;
                    }
                    owner = Some(id);
                }
            }
        }

        let mut commands = self
            .requests
            .values()
            .filter(|r| r.method == "workspace/executeCommand")
            .map(|r| r.client);
        if let Some(cmd_id) = commands.next()
            && commands.all(|other| other == cmd_id)
            && active(cmd_id)
            && (!saw_open || owner == Some(cmd_id))
        {
            return Some(cmd_id);
        }

        if let Some(id) = owner {
            return active(id).then_some(id);
        }

        let mut ready = self
            .peers
            .iter()
            .filter(|(_, p)| p.ready && !p.shutdown)
            .map(|(&id, _)| id);
        let first = ready.next()?;
        ready.next().is_none().then_some(first)
    }

    fn callback(&mut self, mut msg: Value) {
        let method = msg["method"].as_str().unwrap().to_owned();
        let original = msg["id"].take();
        let params = &msg["params"];
        match method.as_str() {
            "client/registerCapability" => {
                for r in params["registrations"].as_array().into_iter().flatten() {
                    if let Some(id) = r["id"].as_str() {
                        self.registrations.insert(id.to_owned(), r.clone());
                    }
                }
            }
            "client/unregisterCapability" => {
                for r in params["unregisterations"].as_array().into_iter().flatten() {
                    if let Some(id) = r["id"].as_str() {
                        self.registrations.remove(id);
                    }
                }
            }
            _ => (),
        }
        if self.headless() {
            self.local_callback(&method, original, params);
            return;
        }
        if matches!(
            method.as_str(),
            "client/registerCapability"
                | "client/unregisterCapability"
                | "window/workDoneProgress/create"
        ) || method.ends_with("/refresh")
        {
            let ids: Vec<_> = self
                .peers
                .iter()
                .filter(|(_, p)| {
                    !p.shutdown
                        && (p.ready || self.result.is_none())
                        && self.peer_supports_callback(p, &method)
                })
                .map(|(&id, _)| id)
                .collect();
            for id in ids.into_iter().skip(1) {
                self.notify_request(id, msg.clone());
            }
        }
        let target = if method == "workspace/applyEdit" {
            self.apply_target(&msg)
        } else {
            self.peers
                .iter()
                .find(|(_, p)| {
                    !p.shutdown
                        && (p.ready || self.result.is_none())
                        && self.peer_supports_callback(p, &method)
                })
                .map(|(&id, _)| id)
        };
        let Some(id) = target else {
            if method != "workspace/applyEdit"
                && self.peers.values().any(|p| {
                    !p.shutdown
                        && (p.ready || self.result.is_none())
                        && !self.peer_supports_callback(p, &method)
                })
            {
                self.local_callback(&method, original, params);
            } else {
                self.unavailable(original, &method);
            }
            return;
        };
        if method == "workspace/applyEdit" && !self.translate_edits(id, &mut msg["params"]["edit"])
        {
            self.unavailable(original, &method);
            return;
        }
        self.next += 1;
        let key = format!("callback/{}/{}", self.gid, self.next);
        msg["id"] = json!(key);
        self.peers.get_mut(&id).unwrap().send(msg);
        self.callbacks.insert(
            key,
            Callback {
                client: id,
                original,
                deadline: (!is_interactive_callback(&method))
                    .then(|| Instant::now() + Duration::from_secs(30)),
                method,
            },
        );
    }
}

fn recover_full_sync(changes: &Value, encoding: PositionEncoding) -> Option<String> {
    let arr = changes.as_array()?;
    let start = arr.iter().rposition(|c| c.get("range").is_none())?;
    let mut buf = Value::String(String::new());
    update(&mut buf, &Value::Array(arr[start..].to_vec()), encoding)?;
    match buf {
        Value::String(s) => Some(s),
        _ => None,
    }
}

fn update(buffer: &mut Value, changes: &Value, encoding: PositionEncoding) -> Option<()> {
    let Value::String(text) = buffer else {
        return None;
    };
    for change in changes.as_array()? {
        let replacement = change["text"].as_str()?;
        if let Some(range) = change.get("range") {
            let start = encoding.offset(text, &range["start"])?;
            let end = encoding.offset(text, &range["end"])?;
            text.get(start..end)?;
            text.replace_range(start..end, replacement);
        } else {
            text.clear();
            text.push_str(replacement);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_incremental_edits() {
        for (encoding, column) in [
            (PositionEncoding::Utf8, 4),
            (PositionEncoding::Utf16, 2),
            (PositionEncoding::Utf32, 1),
        ] {
            let mut buffer = json!("old");
            let changes = json!([{"text":"start\r\n🦀!"},
                {"range":{"start":{"line":1,"character":column},"end":{"line":1,"character":column+1}},"text":"?"}]);
            update(&mut buffer, &changes, encoding).unwrap();
            assert_eq!(buffer, "start\r\n🦀?");
        }
    }

    #[test]
    fn rejects_stale_upstream_edit_matching_local_version() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        let mut peer = Peer::new(tx.clone(), err_tx, json!(1), json!({}));
        peer.open.insert(
            "file:///x.rs".into(),
            OpenDoc {
                msg: json!({"params":{"textDocument":{"uri":"file:///x.rs","version":2}}}),
                synced: true,
            },
        );
        peer.open.insert(
            "file:///y.rs".into(),
            OpenDoc {
                msg: json!({"params":{"textDocument":{"uri":"file:///y.rs","version":1}}}),
                synced: true,
            },
        );
        let mut versions = HashMap::new();
        versions.insert("file:///x.rs".into(), json!(3)); // Upstream is at v3.
        versions.insert("file:///y.rs".into(), json!(9)); // Upstream is at v9.

        // Group::server rejects stale rename, drops stale codeAction edits, and rejects stale codeAction/resolve.
        let (up_tx, _up_rx) = tokio::sync::mpsc::channel(8);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        group.versions = versions;
        group.attach(7, peer);

        // Atomic validation: even if the first entry is fresh, a stale second entry leaves both unmutated.
        let mut atomic = json!({
            "documentChanges": [
                {"textDocument": {"uri": "file:///y.rs", "version": 9}, "edits": []},
                {"textDocument": {"uri": "file:///x.rs", "version": 2}, "edits": []}
            ]
        });
        assert!(!group.translate_edits(7, &mut atomic));
        assert_eq!(atomic["documentChanges"][0]["textDocument"]["version"], 9);

        for (req_id, method, result) in [
            (
                10,
                "textDocument/rename",
                json!({"documentChanges": [{"textDocument": {"uri": "file:///x.rs", "version": 2}, "edits": []}]}),
            ),
            (
                11,
                "textDocument/codeAction",
                json!([
                    {"title": "stale", "edit": {"documentChanges": [{"textDocument": {"uri": "file:///x.rs", "version": 2}, "edits": []}]}},
                    {"title": "fresh", "edit": {"documentChanges": [{"textDocument": {"uri": "file:///y.rs", "version": 9}, "edits": []}]}}
                ]),
            ),
            (
                12,
                "codeAction/resolve",
                json!({"title": "stale", "edit": {"documentChanges": [{"textDocument": {"uri": "file:///x.rs", "version": 2}, "edits": []}]}}),
            ),
        ] {
            group.requests.insert(
                req_id,
                Pending {
                    client: 7,
                    original: json!(req_id),
                    method: method.into(),
                    tokens: vec![],
                    cancelled_at: None,
                },
            );
            group.server(json!({"id": req_id, "result": result}));
        }

        let r_rename = rx.try_recv().unwrap();
        assert_eq!(r_rename["error"]["code"], -32801);
        let r_ca = rx.try_recv().unwrap();
        assert_eq!(r_ca["result"].as_array().unwrap().len(), 1);
        assert_eq!(r_ca["result"][0]["title"], "fresh");
        assert_eq!(
            r_ca["result"][0]["edit"]["documentChanges"][0]["textDocument"]["version"],
            1
        );
        let r_resolve = rx.try_recv().unwrap();
        assert_eq!(r_resolve["error"]["code"], -32801);
    }

    #[test]
    fn interactive_callbacks_have_no_timeout_and_fail_on_shutdown() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(16);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let _ = up_rx.try_recv().unwrap(); // initialize
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        let mut peer = Peer::new(tx, err_tx, json!(1), json!({}));
        peer.ready = true;
        group.result = Some(json!({"capabilities": {}}));
        group.initialized = true;
        group.attach(7, peer);
        let _ = rx.try_recv().unwrap(); // init response

        group.server(json!({"id":"cb-msg","method":"window/showMessageRequest","params":{"type":3,"message":"choose"}}));
        group.server(
            json!({"id":"cb-doc","method":"window/showDocument","params":{"uri":"file:///x.rs"}}),
        );
        group.server(
            json!({"id":"cb-cfg","method":"workspace/configuration","params":{"items":[]}}),
        );

        assert_eq!(group.callbacks.len(), 3);
        let interactive_count = group
            .callbacks
            .values()
            .filter(|c| c.deadline.is_none())
            .count();
        assert_eq!(interactive_count, 2);
        assert!(
            group
                .callbacks
                .values()
                .any(|c| c.method == "workspace/configuration" && c.deadline.is_some())
        );

        group.expire();
        assert_eq!(group.callbacks.len(), 3);

        // Shutting down the peer cancels and answers all pending callbacks upstream.
        group.client(7, json!({"id":99,"method":"shutdown","params":null}));
        assert!(group.callbacks.is_empty());
        let mut replies = vec![];
        while let Ok(msg) = up_rx.try_recv() {
            replies.push(msg);
        }
        assert!(
            replies
                .iter()
                .any(|m| m["id"] == "cb-msg" && m["result"].is_null()),
            "{replies:?}"
        );
        assert!(
            replies
                .iter()
                .any(|m| m["id"] == "cb-doc" && m["result"]["success"] == false),
            "{replies:?}"
        );
        assert!(
            replies
                .iter()
                .any(|m| m["id"] == "cb-cfg" && m["error"]["code"] == -32800),
            "{replies:?}"
        );
    }

    #[test]
    fn initialize_work_done_token_rewritten_and_forwarded() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(16);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({"capabilities": {}}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: Some((7, json!("editor-init-tok"))),
            },
        );
        assert!(group.upstream_params.get("workDoneToken").is_none());
        let init_req = up_rx.try_recv().unwrap();
        let upstream_tok = init_req["params"]["workDoneToken"].clone();
        assert_eq!(upstream_tok, "mux/1/0/workDoneToken");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        group.attach(
            7,
            Peer::new(tx, err_tx, json!(1), json!({"capabilities": {}})),
        );

        group.server(json!({
            "method": "$/progress",
            "params": {"token": upstream_tok, "value": {"kind": "begin", "title": "indexing"}}
        }));
        let progress = rx.try_recv().unwrap();
        assert_eq!(progress["method"], "$/progress");
        assert_eq!(progress["params"]["token"], "editor-init-tok");

        group.client(
            7,
            json!({"method": "window/workDoneProgress/cancel", "params": {"token": "editor-init-tok"}}),
        );
        let cancel = up_rx.try_recv().unwrap();
        assert_eq!(cancel["method"], "window/workDoneProgress/cancel");
        assert_eq!(cancel["params"]["token"], "mux/1/0/workDoneToken");

        group.server(json!({"id": 0, "result": {"capabilities": {}}}));
        assert!(group.init_progress.is_none());
    }

    #[test]
    fn did_change_replay_failure_degrades_gracefully_and_recovers() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(16);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let _ = up_rx.try_recv().unwrap(); // initialize
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        let mut peer = Peer::new(tx, err_tx, json!(1), json!({}));
        peer.ready = true;
        group.result = Some(json!({"capabilities": {}}));
        group.initialized = true;
        group.attach(7, peer);
        let _ = rx.try_recv().unwrap();

        let uri = "file:///a.rs";
        group.client(
            7,
            json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"rust","version":1,"text":"fn f() {}"}}}),
        );
        let _ = up_rx.try_recv().unwrap();

        // Invalid out-of-range incremental edit must NOT stall/disconnect the peer and MUST forward upstream.
        group.client(
            7,
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"range":{"start":{"line":99,"character":0},"end":{"line":99,"character":1}},"text":"bad"}]}}),
        );
        assert!(group.alive());
        assert!(group.has(7));
        let forwarded = up_rx.try_recv().unwrap();
        assert_eq!(forwarded["method"], "textDocument/didChange");
        assert!(matches!(group.document(uri), Some(OpenDocument::Unsynced)));

        // Full-document sync recovers tracking cleanly.
        group.client(
            7,
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":3},"contentChanges":[{"text":"fn recovered() {}"}]}}),
        );
        match group.document(uri) {
            Some(OpenDocument::Synced(doc)) => {
                assert_eq!(doc["text"], "fn recovered() {}");
                assert_eq!(doc["version"], 3);
            }
            _ => panic!("expected recovered synced document"),
        }
    }

    #[test]
    fn sole_peer_absorbs_burst_in_overflow_and_drains_in_order() {
        let (up_tx, _up_rx) = tokio::sync::mpsc::channel(8);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        let mut peer = Peer::new(tx, err_tx, json!(1), json!({}));
        peer.ready = true;
        group.result = Some(json!({"capabilities": {}}));
        group.attach(7, peer);

        for i in 0..10 {
            group.server(json!({"method":"test/burst","params":i}));
        }
        assert!(group.alive());
        assert!(group.has(7));

        let mut received = vec![];
        while received.len() < 11 {
            while let Ok(msg) = rx.try_recv() {
                received.push(msg);
            }
            assert!(group.alive());
        }
        // First message is initialize response, followed by 0..10 in exact FIFO order.
        let burst: Vec<_> = received[1..]
            .iter()
            .map(|m| m["params"].as_i64().unwrap())
            .collect();
        assert_eq!(burst, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn cross_peer_translate_edits_blocks_changes_and_document_changes() {
        let (up_tx, _up_rx) = tokio::sync::mpsc::channel(8);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let (tx_a, _rx_a) = tokio::sync::mpsc::channel(8);
        let (err_a, _err_rx_a) = tokio::sync::mpsc::channel(8);
        let mut peer_a = Peer::new(tx_a, err_a, json!(1), json!({}));
        peer_a.open.insert(
            "file:///a.rs".into(),
            OpenDoc {
                msg: json!({"params":{"textDocument":{"uri":"file:///a.rs","version":1}}}),
                synced: true,
            },
        );
        let (tx_b, _rx_b) = tokio::sync::mpsc::channel(8);
        let (err_b, _err_rx_b) = tokio::sync::mpsc::channel(8);
        let mut peer_b = Peer::new(tx_b, err_b, json!(2), json!({}));
        peer_b.open.insert(
            "file:///b.rs".into(),
            OpenDoc {
                msg: json!({"params":{"textDocument":{"uri":"file:///b.rs","version":4}}}),
                synced: true,
            },
        );
        peer_b.desynced.insert("file:///c.rs".into());
        group.versions.insert("file:///a.rs".into(), json!(1));
        group.versions.insert("file:///b.rs".into(), json!(4));
        group.attach(1, peer_a);
        group.attach(2, peer_b);

        // `changes` touching peer B's open file must be rejected.
        let mut via_changes = json!({"changes": {"file:///b.rs": []}});
        assert!(!group.translate_edits(1, &mut via_changes));

        // `changes` touching peer B's desynced file must be rejected.
        let mut via_desynced = json!({"changes": {"file:///c.rs": []}});
        assert!(!group.translate_edits(1, &mut via_desynced));

        // `documentChanges` touching peer B's open file must be rejected without mutating peer A's entry.
        let mut via_doc_changes = json!({
            "documentChanges": [
                {"textDocument": {"uri": "file:///a.rs", "version": 1}, "edits": []},
                {"textDocument": {"uri": "file:///b.rs", "version": null}, "edits": []}
            ]
        });
        assert!(!group.translate_edits(1, &mut via_doc_changes));

        // `changes` touching only peer A's file and a closed file succeeds.
        let mut safe_edit = json!({"changes": {"file:///a.rs": [], "file:///closed.rs": []}});
        assert!(group.translate_edits(1, &mut safe_edit));
    }

    #[test]
    fn handshake_detach_recovers_headless_and_expires_waiters() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(16);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let _ = up_rx.try_recv().unwrap(); // initialize
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        group.attach(7, Peer::new(tx, err_tx, json!(1), json!({})));
        // Server responded to initialize, editor has NOT sent `initialized` yet.
        group.server(json!({"id": 0, "result": {"capabilities": {}}}));
        assert!(!group.initialized);

        let (wait_tx, mut wait_rx) = tokio::sync::oneshot::channel();
        group.prepare(
            crate::tools::Source {
                server_name: "test".into(),
                language_id: "rust".into(),
                uri: "file:///a.rs".into(),
                text: Arc::new("fn f() {}".into()),
                group: 0,
                revision: 0,
                encoding: PositionEncoding::Utf16,
            },
            wait_tx,
        );
        assert!(wait_rx.try_recv().is_err());

        // Editor detaches mid-handshake; group must finish headless init and unblock waiter.
        group.detach(7);
        assert!(group.initialized);
        let init_notif = up_rx.try_recv().unwrap();
        assert_eq!(init_notif["method"], "initialized");
        let src = wait_rx.try_recv().unwrap().unwrap();
        assert_eq!(src.group, 1);

        // Idle warm headless group expires once `last_used` passes idle TTL.
        group.agent.last_used = Instant::now() - Duration::from_secs(700);
        group.expire();
        assert!(!group.agent.keep_warm);
        assert!(!group.alive());

        // Separate uninitialized group expires timed-out waiters and prunes closed channels.
        let (up_tx2, _up_rx2) = tokio::sync::mpsc::channel(8);
        let mut uninit = Group::new(
            2,
            up_tx2,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 2,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let mk_src = || crate::tools::Source {
            server_name: "test".into(),
            language_id: "rust".into(),
            uri: "file:///a.rs".into(),
            text: Arc::new("fn f() {}".into()),
            group: 0,
            revision: 0,
            encoding: PositionEncoding::Utf16,
        };
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        uninit.prepare(mk_src(), closed_tx);
        drop(closed_rx);
        let (timeout_tx, mut timeout_rx) = tokio::sync::oneshot::channel();
        uninit.prepare(mk_src(), timeout_tx);
        uninit.agent.expire_waiters_for_test();
        uninit.tick();
        let Err(err) = timeout_rx.try_recv().unwrap() else {
            panic!("expected timeout error");
        };
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[test]
    fn headless_registrations_replay_and_unadvertised_callbacks_handled_locally() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(16);
        let headless_params = json!({
            "capabilities": {
                "experimental": {"serverStatusNotification": true},
                "workspace": {"workspaceFolders": true, "configuration": true}
            },
            "workspaceFolders": [{"uri": "file:///repo", "name": "repo"}]
        });
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: headless_params,
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let _ = up_rx.try_recv().unwrap(); // initialize
        group.server(json!({"id": 0, "result": {"capabilities": {}}}));
        let _ = up_rx.try_recv().unwrap(); // initialized

        // Server registers a capability while group is headless.
        group.server(json!({
            "id": "reg-1",
            "method": "client/registerCapability",
            "params": {"registrations": [{"id": "r1", "method": "workspace/didChangeWatchedFiles"}]}
        }));
        let reg_ack = up_rx.try_recv().unwrap();
        assert_eq!(reg_ack["id"], "reg-1");
        assert!(group.registrations.contains_key("r1"));

        // Minimal `{}` editor adopts the group; upstream_params must stay untouched.
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        group.attach(
            9,
            Peer::new(tx, err_tx, json!(1), json!({"capabilities": {}})),
        );
        let _ = rx.try_recv().unwrap(); // init response
        group.client(9, json!({"method": "initialized", "params": {}}));
        let replayed = rx.try_recv().unwrap();
        assert_eq!(replayed["method"], "client/registerCapability");
        assert_eq!(replayed["params"]["registrations"][0]["id"], "r1");

        // Server asks for `workspace/configuration` which headless advertised but minimal editor did NOT.
        group.server(json!({
            "id": "cfg-1",
            "method": "workspace/configuration",
            "params": {"items": [{"section": "a"}, {"section": "b"}]}
        }));
        // Must be answered locally without forwarding to the minimal editor.
        assert!(rx.try_recv().is_err());
        let cfg_reply = up_rx.try_recv().unwrap();
        assert_eq!(cfg_reply["id"], "cfg-1");
        assert_eq!(cfg_reply["result"], json!([null, null]));
    }

    #[test]
    fn upstream_overflow_absorbs_burst_and_drains_fifo() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(2);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        for i in 0..10 {
            group.upstream(json!({"method": "test/n", "params": i}));
        }
        assert!(!group.failed);
        assert!(group.out_waiting.load(Ordering::Acquire));

        let mut drained = vec![];
        while drained.len() < 11 {
            while let Ok(msg) = up_rx.try_recv() {
                drained.push(msg);
            }
            group.drain_upstream();
        }
        assert!(!group.out_waiting.load(Ordering::Acquire));
        let seq: Vec<_> = drained[1..]
            .iter()
            .map(|m| m["params"].as_i64().unwrap())
            .collect();
        assert_eq!(seq, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn pending_cap_and_cancelled_cleanup_bound_memory() {
        let (up_tx, mut up_rx) = tokio::sync::mpsc::channel(2048);
        let mut group = Group::new(
            1,
            up_tx,
            GroupSpec {
                command: vec!["lsp".into()],
                pid: 1,
                params: json!({}),
                private: false,
                workspace_root: PathBuf::from("."),
                init_token: None,
            },
        );
        let _ = up_rx.try_recv().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(2048);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        let mut peer = Peer::new(tx, err_tx, json!(1), json!({}));
        peer.ready = true;
        group.result = Some(json!({"capabilities": {}}));
        group.initialized = true;
        group.attach(7, peer);
        let _ = rx.try_recv().unwrap();

        for i in 0..MAX_PENDING_PER_PEER {
            group.client(7, json!({"id": i, "method": "test/req", "params": {}}));
        }
        assert_eq!(group.requests.len(), MAX_PENDING_PER_PEER);
        // One more exceeds the cap and gets rejected immediately.
        group.client(7, json!({"id": 99999, "method": "test/req", "params": {}}));
        let rejected = rx.try_recv().unwrap();
        assert_eq!(rejected["id"], 99999);
        assert_eq!(rejected["error"]["code"], -32803);

        // Mark request 0 cancelled long ago and verify expire() sweeps it.
        group.client(7, json!({"method": "$/cancelRequest", "params": {"id": 0}}));
        let first_key = *group.requests.keys().next().unwrap();
        group.requests.get_mut(&first_key).unwrap().cancelled_at =
            Some(Instant::now() - CANCELLED_PENDING_TTL - Duration::from_secs(1));
        group.expire();
        assert_eq!(group.requests.len(), MAX_PENDING_PER_PEER - 1);
        let swept = rx.try_recv().unwrap();
        assert_eq!(swept["id"], 0);
        assert_eq!(swept["error"]["code"], -32800);
    }
}
