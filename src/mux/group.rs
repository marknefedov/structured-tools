mod agent;
use super::{Id, Out};
use crate::{
    error,
    tools::{encoded_offset, uri_key},
};
use agent::Agent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::time::{Duration, Instant};

pub(super) struct Peer {
    out: Out,
    pub init_id: Value,
    ready: bool,
    shutdown: bool,
    // Keep didOpen snapshots current for replay on a workspace or buffer fork.
    open: BTreeMap<String, Value>,
    queued: Vec<Value>,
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
    pub agent: Agent,
    pub params: Value,
    out: Out,
    peers: BTreeMap<Id, Peer>,
    private: bool,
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
    ) -> Self {
        let mut group = Self {
            gid,
            command,
            pid,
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
        !self.failed && (!self.peers.is_empty() || self.agent.language.is_some())
    }
    pub fn has(&self, id: Id) -> bool {
        self.peers.contains_key(&id)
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

    // An editor can change a uniquely held file without losing the index.
    // Split before two different buffers could occupy one upstream URI.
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
        self.agent.edits.retain(|_, edit| edit.client != id);
        let mut peer = self.peers.remove(&id).unwrap();
        for (uri, open) in &peer.open {
            if self.other_open(id, uri).is_none() {
                self.close(uri, &open["params"]["textDocument"]["uri"]);
            }
        }
        let cancel: Vec<_> = self
            .requests
            .iter()
            .filter(|(_, r)| r.client == id)
            .map(|(&n, _)| n)
            .collect();
        for n in cancel {
            let pending = self.requests.remove(&n).unwrap();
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
        let keys: Vec<_> = self
            .callbacks
            .iter()
            .filter(|(_, c)| predicate(c))
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            let c = self.callbacks.remove(&key).unwrap();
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
                let encoding = self.result.as_ref().unwrap()["capabilities"]["positionEncoding"]
                    .as_str()
                    .unwrap_or("utf-16");
                if update(
                    &mut open["params"]["textDocument"]["text"],
                    &msg["params"]["contentChanges"],
                    encoding,
                )
                .is_none()
                {
                    // A broken range invalidates this editor's replay state only.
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
                msg["id"] = pending.original;
                if let Some(result) = msg.get_mut("result") {
                    Self::translate_edits(peer, &self.versions, result);
                }
                if let Some(actions) = msg.get_mut("result").and_then(Value::as_array_mut)
                    && pending.method == "textDocument/codeAction"
                {
                    for action in actions {
                        if let Some(edit) = action.get_mut("edit") {
                            Self::translate_edits(peer, &self.versions, edit);
                        }
                    }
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

    fn translate_edits(peer: &Peer, versions: &HashMap<String, Value>, edit: &mut Value) {
        if let Some(changes) = edit
            .get_mut("documentChanges")
            .and_then(Value::as_array_mut)
        {
            for change in changes {
                if let Some(doc) = change.get_mut("textDocument")
                    && let Some(uri) = doc["uri"].as_str()
                    && let Some(open) = peer.open.get(&uri_key(uri))
                    && versions.get(&uri_key(uri)) == Some(&doc["version"])
                {
                    doc["version"] = open["params"]["textDocument"]["version"].clone();
                }
            }
        }
    }
    fn notify_request(&mut self, id: Id, mut msg: Value) {
        self.next += 1;
        msg["id"] = json!(format!("notice/{}/{}", self.gid, self.next));
        self.peers.get_mut(&id).unwrap().send(msg);
    }
    fn apply_target(&self, msg: &Value) -> Option<Id> {
        let mut commands = self
            .requests
            .values()
            .filter(|r| r.method == "workspace/executeCommand")
            .map(|r| r.client);
        if let Some(id) = commands.next() {
            return commands.all(|other| other == id).then_some(id);
        }
        if self.peers.len() == 1 {
            return self.peers.keys().next().copied();
        }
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
        let mut target = None;
        for uri in uris {
            for (&id, p) in &self.peers {
                if p.open.contains_key(&uri_key(uri)) {
                    if target.is_some_and(|other| other != id) {
                        return None;
                    }
                    target = Some(id);
                }
            }
        }
        target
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
            // Mirror to the other editors, but let the primary editor's
            // actual response (including errors) complete the server request.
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
        if method == "workspace/applyEdit" {
            Self::translate_edits(peer, &self.versions, &mut msg["params"]["edit"]);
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
// LSP change ranges address the result of the preceding change in the batch.
fn update(buffer: &mut Value, changes: &Value, encoding: &str) -> Option<()> {
    let Value::String(text) = buffer else {
        return None;
    };
    for change in changes.as_array()? {
        let replacement = change["text"].as_str()?;
        if let Some(range) = change.get("range") {
            let start = encoded_offset(text, &range["start"], encoding)?;
            let end = encoded_offset(text, &range["end"], encoding)?;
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
        for (encoding, column) in [("utf-8", 4), ("utf-16", 2), ("utf-32", 1)] {
            let mut buffer = json!("old");
            let changes = json!([{"text":"start\r\n🦀!"},
                {"range":{"start":{"line":1,"character":column},"end":{"line":1,"character":column+1}},"text":"?"}]);
            update(&mut buffer, &changes, encoding).unwrap();
            assert_eq!(buffer, "start\r\n🦀?");
        }
    }
}
