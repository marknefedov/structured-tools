mod agent;
use super::{Id, Out, StderrOut};
use crate::{
    error,
    lsp::{PositionEncoding, file_path, uri_key},
};
use agent::Agent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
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
    ready: bool,
    shutdown: bool,
    open: BTreeMap<String, OpenDoc>,
    desynced: HashSet<String>,
    queued: Vec<Value>,
    pending_warnings: Vec<String>,
    sent_warnings: HashSet<String>,
    stalled: bool,
}

impl Peer {
    pub fn new(out: Out, stderr: StderrOut, init_id: Value) -> Self {
        Self {
            out,
            stderr,
            overflow: VecDeque::new(),
            init_id,
            ready: false,
            shutdown: false,
            open: BTreeMap::new(),
            desynced: HashSet::new(),
            queued: vec![],
            pending_warnings: vec![],
            sent_warnings: HashSet::new(),
            stalled: false,
        }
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
        self.queued.extend(config);
        self.queued
            .extend(std::mem::take(&mut self.open).into_values().map(|d| d.msg));
        self.queued.push(msg);
    }
}

struct Pending {
    client: Id,
    original: Value,
    method: String,
    tokens: Vec<(Value, Value)>,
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

pub(super) struct Group {
    pub gid: Id,
    pub command: Vec<OsString>,
    pub pid: u32,
    pub workspace_root: PathBuf,
    pub private: bool,
    pub seen_languages: BTreeMap<String, String>,
    pub agent: Agent,
    pub params: Value,
    out: Out,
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
            params: spec.params,
            out,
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

    fn upstream(&mut self, msg: Value) {
        if self.out.try_send(msg).is_err() {
            self.failed = true;
        }
    }

    pub fn alive(&mut self) -> bool {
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
                let key = uri_key(uri);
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
        self.agent.revision += 1;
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
        peer
    }

    pub fn expire(&mut self) {
        if !self.initialized && self.started.elapsed() > Duration::from_secs(90) {
            self.failed = true;
        }
        let now = Instant::now();
        self.fail_callbacks(|c| c.deadline.is_some_and(|deadline| now >= deadline));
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
        if matches!(
            method.as_str(),
            "textDocument/didOpen"
                | "textDocument/didChange"
                | "textDocument/didClose"
                | "workspace/didChangeConfiguration"
                | "workspace/didChangeWorkspaceFolders"
        ) {
            self.agent.revision += 1;
            if method == "textDocument/didOpen"
                && let Some(uri) = msg["params"]["textDocument"]["uri"].as_str()
            {
                self.release_agent_document(&uri_key(uri));
            }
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
            if peer.ready && peer.queued.len() < 256 {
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
                if let Some((&n, _)) = self
                    .requests
                    .iter()
                    .find(|(_, r)| r.client == id && r.original == msg["params"]["id"])
                {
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
                let mut folders = self.params["workspaceFolders"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if let Some(removed) = event["removed"].as_array() {
                    folders.retain(|f| !removed.iter().any(|r| r["uri"] == f["uri"]));
                }
                if let Some(added) = event["added"].as_array() {
                    folders.extend(added.iter().cloned());
                }
                self.params["workspaceFolders"] = Value::Array(folders);
            }
            "workspace/didChangeConfiguration" => {
                if self.configuration.as_ref() == Some(&msg) {
                    return;
                }
                self.configuration = Some(msg.clone());
            }
            "textDocument/didOpen" => {
                let doc = &msg["params"]["textDocument"];
                let Some(uri) = doc["uri"].as_str() else {
                    return;
                };
                if let Some(lang) = doc["languageId"].as_str().filter(|s| !s.is_empty())
                    && let Some(ext) = file_path(uri).and_then(|p| {
                        p.extension()
                            .or_else(|| p.file_name())
                            .and_then(|s| s.to_str())
                            .map(str::to_ascii_lowercase)
                    })
                {
                    self.seen_languages.insert(ext, lang.to_owned());
                }
                let uri = uri_key(uri);
                peer.desynced.remove(&uri);
                peer.open.insert(
                    uri.clone(),
                    OpenDoc {
                        msg: msg.clone(),
                        synced: true,
                    },
                );
                if self.versions.contains_key(&uri) {
                    if let Some(d) = self.diagnostics.get(&uri) {
                        Self::diagnostic(peer, d.clone());
                    }
                    return;
                }
                self.versions.insert(uri.to_owned(), doc["version"].clone());
            }
            "textDocument/didClose" => {
                let Some(uri) = msg["params"]["textDocument"]["uri"].as_str() else {
                    return;
                };
                let key = uri_key(uri);
                peer.desynced.remove(&key);
                if peer.open.remove(&key).is_some() && self.other_open(id, &key).is_none() {
                    self.close(&key, &msg["params"]["textDocument"]["uri"]);
                }
                return;
            }
            "textDocument/didChange" => {
                let Some(uri) = msg["params"]["textDocument"]["uri"].as_str().map(uri_key) else {
                    return;
                };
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
                },
            );
        }
        self.upstream(msg);
    }

    fn diagnostic(peer: &mut Peer, mut msg: Value) {
        if let Some(uri) = msg["params"]["uri"].as_str()
            && let Some(open) = peer.open.get(&uri_key(uri))
        {
            let doc = &open.msg["params"]["textDocument"];
            msg["params"]["uri"] = doc["uri"].clone();
            if !msg["params"]["version"].is_null() {
                msg["params"]["version"] = doc["version"].clone();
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
                && let Some(peer) = self.peers.get_mut(&pending.client)
            {
                let reply_id = pending.original;
                msg["id"] = reply_id.clone();
                if pending.method == "textDocument/codeAction"
                    && let Some(actions) = msg.get_mut("result").and_then(Value::as_array_mut)
                {
                    actions.retain_mut(|action| {
                        action
                            .get_mut("edit")
                            .is_none_or(|edit| Self::translate_edits(peer, &self.versions, edit))
                    });
                } else if pending.method == "codeAction/resolve"
                    && let Some(edit) = msg.get_mut("result").and_then(|r| r.get_mut("edit"))
                {
                    if !Self::translate_edits(peer, &self.versions, edit) {
                        msg = error(reply_id, -32801, "document version changed");
                    }
                } else if let Some(result) = msg.get_mut("result")
                    && !Self::translate_edits(peer, &self.versions, result)
                {
                    msg = error(reply_id, -32801, "document version changed");
                }
                peer.send(msg);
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

    /// Translate upstream edit versions to the target peer's local versions.
    /// Returns false (without mutating `edit`) if a non-null upstream version is stale for an open document.
    fn translate_edits(peer: &Peer, versions: &HashMap<String, Value>, edit: &mut Value) -> bool {
        let Some(changes) = edit
            .get_mut("documentChanges")
            .and_then(Value::as_array_mut)
        else {
            return true;
        };
        for change in changes.iter() {
            let Some(doc) = change.get("textDocument") else {
                continue;
            };
            let Some(uri) = doc["uri"].as_str() else {
                continue;
            };
            let key = uri_key(uri);
            if peer.open.contains_key(&key)
                && !doc["version"].is_null()
                && versions.get(&key) != Some(&doc["version"])
            {
                return false;
            }
        }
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
        true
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
                if p.open.contains_key(&key) {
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
        if self.headless() {
            self.local_callback(&method, original, params);
            return;
        }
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
                .filter(|(_, p)| !p.shutdown && (p.ready || self.result.is_none()))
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
                .find(|(_, p)| !p.shutdown && (p.ready || self.result.is_none()))
                .map(|(&id, _)| id)
        };
        let Some(id) = target else {
            self.unavailable(original, &method);
            return;
        };
        self.next += 1;
        let key = format!("callback/{}/{}", self.gid, self.next);
        msg["id"] = json!(key);
        let peer = self.peers.get_mut(&id).unwrap();
        if method == "workspace/applyEdit"
            && !Self::translate_edits(peer, &self.versions, &mut msg["params"]["edit"])
        {
            self.unavailable(original, &method);
            return;
        }
        peer.send(msg);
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
        let mut peer = Peer::new(tx.clone(), err_tx, json!(1));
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

        // Atomic validation: even if the first entry is fresh, a stale second entry leaves both unmutated.
        let mut atomic = json!({
            "documentChanges": [
                {"textDocument": {"uri": "file:///y.rs", "version": 9}, "edits": []},
                {"textDocument": {"uri": "file:///x.rs", "version": 2}, "edits": []}
            ]
        });
        assert!(!Group::translate_edits(&peer, &versions, &mut atomic));
        assert_eq!(atomic["documentChanges"][0]["textDocument"]["version"], 9);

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
        let mut peer = Peer::new(tx, err_tx, json!(1));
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
        assert!(group.params.get("workDoneToken").is_none());
        let init_req = up_rx.try_recv().unwrap();
        let upstream_tok = init_req["params"]["workDoneToken"].clone();
        assert_eq!(upstream_tok, "mux/1/0/workDoneToken");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let (err_tx, _err_rx) = tokio::sync::mpsc::channel(8);
        group.attach(7, Peer::new(tx, err_tx, json!(1)));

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
        let mut peer = Peer::new(tx, err_tx, json!(1));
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
        let mut peer = Peer::new(tx, err_tx, json!(1));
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
}
