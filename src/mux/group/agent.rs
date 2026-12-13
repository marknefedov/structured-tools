//! Agent state is owned by a Group, alongside editor versions and callbacks.
//! Temporary disk opens only exist while at least one query uses them.
use super::{Group, Id, OpenDocument, notification, response};
use crate::{
    Result, error,
    lsp::{MAX_SOURCE_BYTES, PositionEncoding, file_path, simplified, uri_key},
    mux::agent::Response,
    tools::{Query, Source},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::OwnedMutexGuard;

struct Read {
    reply: Response<(Value, i64)>,
    revision: u64,
    uri: String,
    version: i64,
    deadline: Instant,
    push: bool,
}

pub(super) struct Edit {
    pub client: Id,
    pub(super) reply: Response<Value>,
    pub files: Vec<String>,
    pub _guard: Option<OwnedMutexGuard<()>>,
    deadline: Instant,
}

#[derive(Default)]
pub(in crate::mux) struct Agent {
    pub name: Option<String>,
    pub role: Option<crate::registry::Role>,
    pub keep_warm: bool,
    pub revision: u64,
    pub(super) edits: HashMap<String, Edit>,
    waiting: Vec<(Source, Response<Source>)>,
    pending: HashMap<Id, Read>,
    temporary: HashMap<String, Arc<String>>,
    warmup: Option<Instant>,
    indexing: bool,
}

fn request_limit() -> Duration {
    Duration::from_secs(
        std::env::var("STRUCTURED_TOOLS_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| (1..=90).contains(v))
            .unwrap_or(40),
    )
}

fn local_path(uri: &Value) -> Option<std::path::PathBuf> {
    file_path(uri.as_str()?)?.canonicalize().ok()
}

impl Group {
    pub fn stopped(&mut self, reason: &str) {
        for (_, reply) in self.agent.waiting.drain(..) {
            let _ = reply.send(Err(reason.to_owned().into()));
        }
        for (_, read) in self.agent.pending.drain() {
            let _ = read.reply.send(Err(reason.to_owned().into()));
        }
        for (_, edit) in self.agent.edits.drain() {
            let _ = edit.reply.send(Err(
                "editor disconnected, edit outcome unknown. Check before retrying".into(),
            ));
        }
    }

    pub fn headless(&self) -> bool {
        self.peers.is_empty()
    }

    pub fn compatible(&self, params: &Value) -> bool {
        if self.private {
            return false;
        }
        if self.params == *params {
            return true;
        }
        // Reuse a headless initialization for a plain client with no
        // server-specific negotiation. Rich editors get their own handshake.
        if !self.headless()
            || self.params["capabilities"]["experimental"]["serverStatusNotification"] != true
            || self.params["initializationOptions"] != params["initializationOptions"]
        {
            return false;
        }
        let mut caps = params["capabilities"].clone();
        if let Some(workspace) = caps.get_mut("workspace").and_then(Value::as_object_mut) {
            workspace.remove("applyEdit");
            workspace.remove("workspaceEdit");
            if workspace.is_empty() {
                caps.as_object_mut().unwrap().remove("workspace");
            }
        }
        if caps != json!({}) {
            return false;
        }
        let uri = if let Some(folders) = params["workspaceFolders"].as_array() {
            if folders.len() != 1 {
                return false;
            }
            &folders[0]["uri"]
        } else {
            &params["rootUri"]
        };
        local_path(uri).is_some_and(|p| p == self.workspace_root)
    }

    pub fn covers(&self, target_root: &Path) -> bool {
        if let Some(folders) = self.params["workspaceFolders"].as_array() {
            return folders
                .iter()
                .any(|f| local_path(&f["uri"]).is_some_and(|p| target_root.starts_with(&p)));
        }
        local_path(&self.params["rootUri"]).is_none_or(|p| target_root.starts_with(&p))
    }

    pub fn server_name(&self) -> Option<&str> {
        self.agent
            .name
            .as_deref()
            .or_else(|| self.result.as_ref()?["serverInfo"]["name"].as_str())
            .or_else(|| Path::new(&self.command[0]).file_stem()?.to_str())
    }

    pub fn transitioning(&self) -> bool {
        self.peers.values().any(|p| !p.queued.is_empty())
    }

    pub fn status(&self) -> Value {
        json!({
            "pid": self.pid,
            "server": self.server_name(),
            "executable": simplified(Path::new(&self.command[0])),
            "root": simplified(&self.workspace_root),
            "editors": self.peers.len(),
            "encoding": self.encoding().as_str(),
            "private": self.private,
            "open_documents": self.versions.len(),
        })
    }

    pub fn encoding(&self) -> PositionEncoding {
        PositionEncoding::from_capabilities(self.result.as_ref())
    }

    pub fn document(&self, uri: &str) -> Option<OpenDocument<'_>> {
        if self
            .peers
            .values()
            .any(|p| p.desynced.contains(uri) || p.open.get(uri).is_some_and(|doc| !doc.synced))
        {
            return Some(OpenDocument::Unsynced);
        }
        self.peers.values().find_map(|p| {
            p.open
                .get(uri)
                .map(|d| OpenDocument::Synced(&d.msg["params"]["textDocument"]))
        })
    }

    pub fn owners<'a>(&'a self, uri: &'a str) -> impl Iterator<Item = Id> + 'a {
        self.peers
            .iter()
            .filter(move |(_, p)| p.open.contains_key(uri) || p.desynced.contains(uri))
            .map(|(&id, _)| id)
    }

    pub fn version(&self, uri: &str) -> Option<i64> {
        self.versions.get(uri).and_then(Value::as_i64)
    }

    pub fn prepare(&mut self, src: Source, reply: Response<Source>) {
        self.agent.name = Some(src.server_name.clone());
        if !self.private {
            self.agent.keep_warm = true;
        }
        self.agent.waiting.push((src, reply));
        self.flush();
    }

    fn snapshot(&self, mut src: Source) -> Result<Source> {
        match self.document(&src.uri) {
            Some(OpenDocument::Unsynced) => {
                return Err(format!(
                    "editor buffer for {} is out of sync with proxy; save or reopen the file",
                    src.uri
                )
                .into());
            }
            Some(OpenDocument::Synced(doc)) => {
                let text = doc["text"].as_str().ok_or("missing editor text")?;
                ensure!(
                    text.len() as u64 <= MAX_SOURCE_BYTES,
                    "editor buffer exceeds 4 MiB"
                );
                ensure!(
                    text == *src.text,
                    "editor state changed during lookup, retry"
                );
            }
            None => {}
        }
        src.group = self.gid;
        src.revision = self.agent.revision;
        src.encoding = self.encoding();
        Ok(src)
    }

    pub fn flush(&mut self) {
        if !self.initialized {
            return;
        }
        if self
            .agent
            .warmup
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        for (src, reply) in std::mem::take(&mut self.agent.waiting) {
            let result = if self.agent.indexing {
                Err("workspace still indexing, retry shortly".into())
            } else {
                self.snapshot(src)
            };
            let _ = reply.send(result);
        }
    }

    pub(super) fn agent_initialized(&mut self) {
        if self.headless() {
            self.initialize();
            if self.result.as_ref().unwrap()["serverInfo"]["name"] == "rust-analyzer" {
                self.agent.warmup = Some(Instant::now() + Duration::from_secs(1));
            }
        }
    }

    pub(super) fn indexing(&mut self, msg: &Value) {
        if self.agent.warmup.is_some() {
            self.agent.indexing = msg["params"]["quiescent"] == false;
            self.agent.warmup = if self.agent.indexing {
                Some(self.started + Duration::from_secs(25))
            } else {
                None
            };
        }
    }

    pub(super) fn local_callback(&mut self, method: &str, id: Value, params: &Value) {
        let result = match method {
            "workspace/configuration" => json!(vec![
                Value::Null;
                params["items"].as_array().map_or(0, Vec::len)
            ]),
            "workspace/workspaceFolders" => self.params["workspaceFolders"].clone(),
            "window/workDoneProgress/create"
            | "window/showMessageRequest"
            | "client/registerCapability"
            | "client/unregisterCapability" => Value::Null,
            m if m.ends_with("/refresh") => Value::Null,
            "workspace/applyEdit" => json!({"applied":false,"failureReason":"no editor attached"}),
            _ => return self.upstream(error(id, -32601, "Unsupported client method")),
        };
        self.upstream(response(id, result));
    }

    pub fn query(&mut self, mut q: Query, reply: Response<(Value, i64)>) {
        let uri = q.source.uri;
        self.next += 1;
        let id = self.next;
        if !uri.is_empty() {
            match self.document(&uri) {
                Some(OpenDocument::Unsynced) => {
                    let _ = reply.send(Err(
                        "editor buffer is out of sync with proxy; save or reopen the file".into(),
                    ));
                    return;
                }
                Some(OpenDocument::Synced(doc)) => {
                    if doc["text"].as_str() != Some(q.source.text.as_str()) {
                        let _ = reply.send(Err("editor state changed during lookup, retry".into()));
                        return;
                    }
                    if q.params["textDocument"].is_object() {
                        q.params["textDocument"]["uri"] = doc["uri"].clone();
                    }
                }
                None => {
                    if let Some(text) = self.agent.temporary.get(&uri) {
                        if text != &q.source.text {
                            let _ =
                                reply.send(Err("file changed during another query, retry".into()));
                            return;
                        }
                    } else {
                        self.upstream(notification(
                            "textDocument/didOpen",
                            json!({"textDocument":{
                                "uri":uri,"languageId":q.source.language_id,"version":id,"text":q.source.text.as_str()
                            }}),
                        ));
                        self.versions.insert(uri.clone(), json!(id));
                        self.agent.temporary.insert(uri.clone(), q.source.text);
                    }
                }
            }
        }
        let version = if uri.is_empty() {
            0
        } else {
            self.version(&uri).unwrap_or_default()
        };
        let provider = &self.result.as_ref().unwrap()["capabilities"]["diagnosticProvider"];
        let push =
            q.method == "textDocument/diagnostic" && !provider.is_object() && provider != true;
        let limit = q.timeout.unwrap_or_else(request_limit);
        self.agent.pending.insert(
            id,
            Read {
                reply,
                revision: q.source.revision,
                uri: uri.clone(),
                version,
                deadline: Instant::now() + limit,
                push,
            },
        );
        if push {
            if let Some(m) = self.diagnostics.get(&uri) {
                self.finish(id, Ok(m["params"]["diagnostics"].clone()));
            }
        } else {
            self.upstream(json!({"jsonrpc":"2.0","id":id,"method":q.method,"params":q.params}));
        }
    }

    pub(super) fn agent_reply(&mut self, id: Id, msg: &mut Value) -> bool {
        if !self.agent.pending.contains_key(&id) {
            return false;
        }
        let result = if msg["error"].is_null() {
            Ok(msg["result"].take())
        } else {
            Err(format!("LSP error: {}", msg["error"]).into())
        };
        self.finish(id, result);
        true
    }

    pub(super) fn deliver_diagnostics(&mut self, uri: &str, msg: &Value) {
        let ids: Vec<_> = self
            .agent
            .pending
            .iter()
            .filter(|(_, r)| r.push && r.uri == uri)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.finish(id, Ok(msg["params"]["diagnostics"].clone()));
        }
    }

    fn finish(&mut self, id: Id, result: Result<Value>) {
        let Some(read) = self.agent.pending.remove(&id) else {
            return;
        };
        let result = if read.revision != self.agent.revision {
            Err("editor state changed during lookup, retry".into())
        } else {
            result.map(|value| (value, read.version))
        };
        let _ = read.reply.send(result);
        if !read.uri.is_empty()
            && !self.agent.pending.values().any(|r| r.uri == read.uri)
            && self.agent.temporary.remove(&read.uri).is_some()
        {
            self.close(&read.uri, &json!(read.uri));
        }
    }

    pub(super) fn release_agent_document(&mut self, uri: &str) {
        if !self.agent.temporary.contains_key(uri) {
            return;
        }
        let ids: Vec<_> = self
            .agent
            .pending
            .iter()
            .filter(|(_, r)| r.uri == uri)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.cancel(id);
        }
    }

    fn cancel(&mut self, id: Id) {
        let reason = if self.agent.pending[&id].push {
            "server did not publish diagnostics before timeout"
        } else {
            self.upstream(notification("$/cancelRequest", json!({"id":id})));
            "language server request timed out"
        };
        self.finish(id, Err(reason.into()));
    }

    pub(super) fn tick(&mut self) {
        self.flush();
        let now = Instant::now();
        let expired: Vec<_> = self
            .agent
            .pending
            .iter()
            .filter(|(_, r)| r.reply.is_closed() || now >= r.deadline)
            .map(|(&id, _)| id)
            .collect();
        for id in expired {
            self.cancel(id);
        }
        let late: Vec<_> = self
            .agent
            .edits
            .extract_if(|_, edit| now >= edit.deadline)
            .collect();
        for (key, edit) in late {
            if let Some(peer) = self.peers.get_mut(&edit.client) {
                peer.send(notification("$/cancelRequest", json!({"id":key})));
            }
            let _ = edit.reply.send(Err(
                "workspace/applyEdit timed out, outcome unknown. Check before retrying".into(),
            ));
        }
    }

    pub fn edit_target(&self, owner: Option<Id>) -> Result<Option<Id>> {
        let capable = self.params["capabilities"]["workspace"]["applyEdit"] == true;
        if let Some(id) = owner {
            ensure!(
                capable && self.peers[&id].ready && !self.peers[&id].shutdown,
                "editor cannot accept workspace/applyEdit"
            );
            return Ok(Some(id));
        }
        Ok(if capable && self.peers.len() == 1 {
            self.peers
                .iter()
                .find(|(_, p)| p.ready && !p.shutdown)
                .map(|(&id, _)| id)
        } else {
            None
        })
    }

    pub fn apply_edit(
        &mut self,
        client: Id,
        mut payload: Value,
        files: Vec<String>,
        guard: Option<OwnedMutexGuard<()>>,
        reply: Response<Value>,
    ) {
        self.next += 1;
        let key = format!("mcp-edit/{}/{}", self.gid, self.next);
        let peer = self.peers.get_mut(&client).unwrap();
        let mut changes = serde_json::Map::new();
        for change in payload["documentChanges"].as_array_mut().unwrap() {
            let doc = &mut change["textDocument"];
            let uri = doc["uri"].as_str().unwrap();
            if let Some(open) = peer.open.get(&uri_key(uri)) {
                let editor_doc = &open.msg["params"]["textDocument"];
                *doc = json!({"uri":editor_doc["uri"],"version":editor_doc["version"]});
            }
            changes.insert(
                doc["uri"].as_str().unwrap().to_owned(),
                change["edits"].clone(),
            );
        }
        if self.params["capabilities"]["workspace"]["workspaceEdit"]["documentChanges"] != true {
            payload = json!({"changes":changes});
        }
        peer.send(
            json!({"jsonrpc":"2.0","id":key,"method":"workspace/applyEdit",
            "params":{"label":"structured-tools","edit":payload}}),
        );
        self.agent.edits.insert(
            key,
            Edit {
                client,
                reply,
                files,
                _guard: guard,
                deadline: Instant::now() + Duration::from_secs(30),
            },
        );
    }

    pub(super) fn edit_reply(&mut self, client: Id, msg: &Value) -> bool {
        let Some(key) = msg["id"].as_str() else {
            return false;
        };
        if self.agent.edits.get(key).is_none_or(|c| c.client != client) {
            return false;
        }
        let edit = self.agent.edits.remove(key).unwrap();
        let result = if msg["result"]["applied"] == true {
            Ok(json!({"applied":true,"via":"editor","files":edit.files}))
        } else {
            let why = msg["result"]["failureReason"]
                .as_str()
                .or_else(|| msg["error"]["message"].as_str())
                .unwrap_or("edit declined");
            Err(format!("workspace/applyEdit: {why}").into())
        };
        let _ = edit.reply.send(result);
        true
    }
}
