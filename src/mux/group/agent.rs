//! Agent state is owned by a Group, alongside editor versions and callbacks.
//! Temporary disk opens only exist while at least one query uses them.
use super::{Group, Id, notification, response};
use crate::{
    error,
    mux::agent::Response,
    tools::{Query, Source, uri_key},
};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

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
    reply: Response<Value>,
    deadline: Instant,
}

#[derive(Default)]
pub(in crate::mux) struct Agent {
    pub language: Option<&'static str>,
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

impl Group {
    pub fn stopped(&mut self, reason: &str) {
        for (_, reply) in self.agent.waiting.drain(..) {
            let _ = reply.send(Err(anyhow!("{reason}")));
        }
        for (_, read) in self.agent.pending.drain() {
            let _ = read.reply.send(Err(anyhow!("{reason}")));
        }
    }

    pub fn headless(&self) -> bool {
        self.peers.is_empty()
    }
    pub fn compatible(&self, params: &Value, root: &Path) -> bool {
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
            || !params["initializationOptions"].is_null()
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
        uri.as_str()
            .and_then(|v| url::Url::parse(v).ok())
            .and_then(|u| u.to_file_path().ok())
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p == root)
    }
    pub fn covers(&self, root: &Path) -> bool {
        let local = |uri: &Value| {
            url::Url::parse(uri.as_str()?)
                .ok()?
                .to_file_path()
                .ok()?
                .canonicalize()
                .ok()
        };
        if let Some(folders) = self.params["workspaceFolders"].as_array() {
            return folders
                .iter()
                .any(|f| local(&f["uri"]).is_some_and(|p| p == root));
        }
        local(&self.params["rootUri"]).is_none_or(|p| p == root)
    }
    pub fn server_name(&self) -> Option<&str> {
        self.agent
            .language
            .or_else(|| self.result.as_ref()?["serverInfo"]["name"].as_str())
            .or_else(|| Path::new(&self.command[0]).file_stem()?.to_str())
    }
    pub fn transitioning(&self) -> bool {
        self.peers.values().any(|p| !p.queued.is_empty())
    }
    pub fn status(&self) -> Value {
        json!({"pid":self.pid,"server":self.server_name(),"editors":self.peers.len(),"encoding":self.encoding(),
            "private":self.private,"open_documents":self.versions.len()})
    }
    fn encoding(&self) -> &str {
        self.result
            .as_ref()
            .and_then(|r| r["capabilities"]["positionEncoding"].as_str())
            .unwrap_or("utf-16")
    }
    pub fn document(&self, uri: &str) -> Option<&Value> {
        self.peers
            .values()
            .find_map(|p| p.open.get(uri).map(|m| &m["params"]["textDocument"]))
    }
    pub fn owners<'a>(&'a self, uri: &'a str) -> impl Iterator<Item = Id> + 'a {
        self.peers
            .iter()
            .filter(move |(_, p)| p.open.contains_key(uri))
            .map(|(&id, _)| id)
    }
    pub fn version(&self, uri: &str) -> Option<i64> {
        self.versions.get(uri).and_then(Value::as_i64)
    }

    pub fn prepare(&mut self, src: Source, reply: Response<Source>) {
        self.agent.language = Some(src.language.server);
        self.agent.waiting.push((src, reply));
        self.flush();
    }
    fn snapshot(&self, mut src: Source) -> Result<Source> {
        if let Some(doc) = self.document(&src.uri) {
            let text = doc["text"].as_str().context("missing editor text")?;
            ensure!(text.len() <= 4 * 1024 * 1024, "editor buffer exceeds 4 MiB");
            src.text = Arc::new(text.to_owned());
        }
        src.group = self.gid;
        src.revision = self.agent.revision;
        src.encoding = self.encoding().to_owned();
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
                Err(anyhow!("workspace still indexing, retry shortly"))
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
        if let Some(doc) = self.document(&uri) {
            if q.params["textDocument"].is_object() {
                q.params["textDocument"]["uri"] = doc["uri"].clone();
            }
        } else if let Some(text) = self.agent.temporary.get(&uri) {
            if text != &q.source.text {
                let _ = reply.send(Err(anyhow!("file changed during another query, retry")));
                return;
            }
        } else {
            self.upstream(notification("textDocument/didOpen",json!({"textDocument":{
                "uri":uri,"languageId":q.source.language.id,"version":id,"text":q.source.text.as_str()
            }})));
            self.versions.insert(uri.clone(), json!(id));
            self.agent.temporary.insert(uri.clone(), q.source.text);
        }
        let version = self.version(&uri).unwrap_or_default();
        let provider = &self.result.as_ref().unwrap()["capabilities"]["diagnosticProvider"];
        let push =
            q.method == "textDocument/diagnostic" && !provider.is_object() && provider != true;
        self.agent.pending.insert(
            id,
            Read {
                reply,
                revision: q.source.revision,
                uri: uri.clone(),
                version,
                deadline: Instant::now() + request_limit(),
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
            Err(anyhow!("LSP error: {}", msg["error"]))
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
            Err(anyhow!("editor state changed during lookup, retry"))
        } else {
            result.map(|value| (value, read.version))
        };
        let _ = read.reply.send(result);
        if !self.agent.pending.values().any(|r| r.uri == read.uri)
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
        self.finish(id, Err(anyhow!(reason)));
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
            .iter()
            .filter(|(_, edit)| now >= edit.deadline)
            .map(|(key, _)| key.clone())
            .collect();
        for key in late {
            let edit = self.agent.edits.remove(&key).unwrap();
            if let Some(peer) = self.peers.get_mut(&edit.client) {
                peer.send(notification("$/cancelRequest", json!({"id":key})));
            }
            let _ = edit.reply.send(Err(anyhow!(
                "workspace/applyEdit timed out, outcome unknown. Check before retrying"
            )));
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
    ) -> Result<oneshot::Receiver<Result<Value>>> {
        self.next += 1;
        let key = format!("mcp-edit/{}/{}", self.gid, self.next);
        let peer = self.peers.get_mut(&client).unwrap();
        let mut changes = serde_json::Map::new();
        for change in payload["documentChanges"].as_array_mut().unwrap() {
            let doc = &mut change["textDocument"];
            let uri = doc["uri"].as_str().unwrap();
            if let Some(open) = peer.open.get(&uri_key(uri)) {
                let editor_doc = &open["params"]["textDocument"];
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
        let (reply, result) = oneshot::channel();
        peer.send(
            json!({"jsonrpc":"2.0","id":key,"method":"workspace/applyEdit",
            "params":{"label":"structured-tools","edit":payload}}),
        );
        self.agent.edits.insert(
            key,
            Edit {
                client,
                reply,
                deadline: Instant::now() + Duration::from_secs(30),
            },
        );
        Ok(result)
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
            Ok(json!({"applied":true,"via":"editor"}))
        } else {
            let why = msg["result"]["failureReason"]
                .as_str()
                .or_else(|| msg["error"]["message"].as_str())
                .unwrap_or("edit declined");
            Err(anyhow!("workspace/applyEdit: {why}"))
        };
        let _ = edit.reply.send(result);
        true
    }
}
