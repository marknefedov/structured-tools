mod agent;
use super::{Id, Out};
use crate::{
    error,
    lsp::{PositionEncoding, file_path, uri_key},
};
use agent::Agent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) struct Peer {
    out: Out,
    pub init_id: Value,
    ready: bool,
    shutdown: bool,
    open: BTreeMap<String, Value>,
    queued: Vec<Value>,
    pending_warnings: Vec<String>,
    sent_warnings: HashSet<String>,
    stalled: bool,
}

impl Peer {
    pub fn new(out: Out, init_id: Value) -> Self {
        Self {
            out,
            init_id,
            ready: false,
            shutdown: false,
            open: BTreeMap::new(),
            queued: vec![],
            pending_warnings: vec![],
            sent_warnings: HashSet::new(),
            stalled: false,
        }
    }
    pub fn send(&mut self, msg: Value) {
        if self.out.try_send(msg).is_err() {
            self.stalled = true;
        }
    }
    fn replay(&mut self, config: Option<Value>, msg: Value) {
        self.queued.extend(config);
        self.queued
            .extend(std::mem::take(&mut self.open).into_values());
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
    deadline: Instant,
}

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

impl Group {
    pub fn new(
        gid: Id,
        out: Out,
        command: Vec<OsString>,
        pid: u32,
        params: Value,
        private: bool,
        workspace_root: PathBuf,
    ) -> Self {
        let mut group = Self {
            gid,
            command,
            pid,
            workspace_root,
            seen_languages: BTreeMap::new(),
            agent: Agent::default(),
            params,
            out,
            private,
            initialized: false,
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
        group.upstream(json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":group.params}));
        group
    }

    fn upstream(&mut self, msg: Value) {
        if self.out.try_send(msg).is_err() {
            self.failed = true;
        }
    }

    pub fn alive(&mut self) -> bool {
        let stale: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| p.stalled)
            .map(|(&id, _)| id)
            .collect();
        for id in stale {
            self.detach(id);
        }
        !self.failed && (!self.peers.is_empty() || (self.agent.keep_warm && !self.private))
    }

    pub fn has(&self, id: Id) -> bool {
        self.peers.contains_key(&id)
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

    fn other_open(&self, id: Id, uri: &str) -> Option<&Value> {
        self.peers
            .iter()
            .filter(|(other, _)| **other != id)
            .find_map(|(_, p)| p.open.get(uri))
    }

    pub fn must_split(&mut self, id: Id, msg: &Value) -> bool {
        if self.private || !self.peers[&id].ready {
            return false;
        }
        let doc = &msg["params"]["textDocument"];
        let diverged = match msg["method"].as_str().unwrap_or_default() {
            "textDocument/didOpen" => doc["uri"]
                .as_str()
                .and_then(|uri| self.other_open(id, &uri_key(uri)))
                .is_some_and(|other| {
                    let old = &other["params"]["textDocument"];
                    old["uri"] != doc["uri"]
                        || old["text"] != doc["text"]
                        || old["languageId"] != doc["languageId"]
                }),
            "textDocument/didChange" => doc["uri"]
                .as_str()
                .is_some_and(|uri| self.other_open(id, &uri_key(uri)).is_some()),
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
        for (_, edit) in self.agent.edits.extract_if(|_, e| e.client == id) {
            let _ = edit.reply.send(Err(
                "editor disconnected, edit outcome unknown. Check before retrying".into(),
            ));
        }
        let mut peer = self.peers.remove(&id).unwrap();
        for (uri, open) in &peer.open {
            if self.other_open(id, uri).is_none() {
                self.close(uri, &open["params"]["textDocument"]["uri"]);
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
        self.fail_callbacks(|c| Instant::now() >= c.deadline);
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
            return;
        }
        if peer.shutdown {
            return;
        }
        if self.result.is_none() {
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
                peer.open.insert(uri.clone(), msg.clone());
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
                if peer.open.remove(&key).is_some() && self.other_open(id, &key).is_none() {
                    self.close(&key, &msg["params"]["textDocument"]["uri"]);
                }
                return;
            }
            "textDocument/didChange" => {
                let Some(uri) = msg["params"]["textDocument"]["uri"].as_str().map(uri_key) else {
                    return;
                };
                let Some(open) = peer.open.get_mut(&uri) else {
                    peer.stalled = true;
                    return;
                };
                let encoding = PositionEncoding::from_capabilities(self.result.as_ref());
                if update(
                    &mut open["params"]["textDocument"]["text"],
                    &msg["params"]["contentChanges"],
                    encoding,
                )
                .is_none()
                {
                    peer.stalled = true;
                    return;
                }
                let version = &mut msg["params"]["textDocument"]["version"];
                open["params"]["textDocument"]["version"] = version.clone();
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
            msg["params"]["uri"] = open["params"]["textDocument"]["uri"].clone();
            if !msg["params"]["version"].is_null() {
                msg["params"]["version"] = open["params"]["textDocument"]["version"].clone();
            }
        }
        peer.send(msg);
    }

    pub fn server(&mut self, mut msg: Value) {
        let Some(method) = msg["method"].as_str() else {
            if msg["id"] == 0 {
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
                doc["version"] = open["params"]["textDocument"]["version"].clone();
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
                method,
                deadline: Instant::now() + Duration::from_secs(30),
            },
        );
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
        let mut peer = Peer::new(tx.clone(), json!(1));
        peer.open.insert(
            "file:///x.rs".into(),
            json!({"params":{"textDocument":{"uri":"file:///x.rs","version":2}}}),
        );
        peer.open.insert(
            "file:///y.rs".into(),
            json!({"params":{"textDocument":{"uri":"file:///y.rs","version":1}}}),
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
            vec!["lsp".into()],
            1,
            json!({}),
            false,
            PathBuf::from("."),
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
}
