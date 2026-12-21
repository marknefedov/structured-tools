use super::*;
use crate::{
    audit::{Answer, Audit, Site},
    edits::Plan,
    feedback::Feedback,
    lsp::{MAX_SOURCE_BYTES, PositionEncoding, file_path, file_uri},
    registry::{ResolvedServer, Role, env_var_name},
    tools::{Query, Source},
};
use group::{CHANGED, Wait, extension};
use std::{
    collections::{BTreeSet, HashMap},
    time::Instant,
};
use tokio::sync::{Mutex, oneshot};

const PROBE_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);
const SESSION: &str = "session changed, retry";
const AMBIGUOUS: &str = "ambiguous language server sessions, pass 'server' to select one";
type FileOpt = (Option<Id>, bool, bool);

#[derive(Clone)]
pub struct Pool {
    pub root: PathBuf,
    pub edits: Arc<Mutex<()>>,
    pub hub: Handle,
}
async fn receive<T>(rx: Wait<T>) -> Result<T> {
    rx.await
        .map_err(|_| "language server session stopped before replying")?
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let r = tokio::task::spawn_blocking(f).await;
    r.map_err(|e| e.to_string())?
}
async fn collect(waits: Vec<Wait<Source>>, primary: bool) -> Result<Vec<Source>> {
    let (mut out, mut last) = (vec![], "no language server available".into());
    for (i, rx) in waits.into_iter().enumerate() {
        match receive(rx).await {
            Ok(src) => out.push(src),
            Err(e) if primary && i == 0 => return Err(e),
            Err(e) => last = e,
        }
    }
    if out.is_empty() { Err(last) } else { Ok(out) }
}
impl Pool {
    pub fn new(root: PathBuf, hub: Handle) -> Self {
        Self {
            root,
            edits: Arc::default(),
            hub,
        }
    }
    async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Router) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, rx) = oneshot::channel();
        let msg = act(move |r| _ = reply.send(f(r)));
        self.hub.0.send(msg).await.map_err(|_| "broker stopped")?;
        receive(rx).await
    }
    pub async fn source(&self, path: &Path, server: Option<&str>, outline: bool) -> Result<Source> {
        let mut s = self.file(path, server, (None, false, outline)).await?;
        Ok(s.remove(0))
    }
    pub async fn sources(&self, p: &Path, s: Option<&str>) -> Result<Vec<Source>> {
        self.file(p, s, (None, s.is_none(), false)).await
    }
    pub async fn refresh_files(&self, target: &Path, files: Vec<PathBuf>) -> Result<()> {
        let uris = files
            .iter()
            .map(|f| file_uri(f))
            .collect::<Result<Vec<_>>>()?;
        let target = target.to_owned();
        let reopen = self
            .call(move |r| {
                let mut reopen = Vec::new();
                let open = |uri: &str| {
                    r.groups
                        .values()
                        .any(|g| g.peers.values().any(|p| p.owns(uri)))
                };
                let available: Vec<_> = files
                    .iter()
                    .zip(&uris)
                    .filter(|(_, u)| !open(u))
                    .map(|(f, _)| f)
                    .collect();
                for group in r.groups.values_mut() {
                    group.refresh_files(&uris);
                    // typescript-language-server relies on tsserver's own delayed
                    // file watcher. Open changed dependencies before their caller.
                    if group.idle()
                        && group.server_name() == Some("typescript-language-server")
                        && let Some(spec) = r.registry.spec_by_command(&group.command)
                    {
                        for &file in &available {
                            if file != &target
                                && group.covers(file)
                                && spec.language_id_for(file).is_some()
                            {
                                reopen.push((group.gid, file.clone()));
                            }
                        }
                    }
                }
                Ok(reopen)
            })
            .await?;
        let deadline = Instant::now() + Duration::from_secs(5);
        for (gid, file) in reopen {
            let mut source = self.source_in_group(&file, gid).await?;
            source.deadline = Some(deadline);
            source.outline(self).await?;
        }
        Ok(())
    }
    // Read many files at once without opening each one on the server. Editor
    // buffers win over disk. Unreadable files are simply absent.
    pub async fn texts(
        &self,
        uris: Vec<String>,
        revision: u64,
    ) -> Result<HashMap<String, Arc<String>>> {
        let (mut out, rest) = self
            .call(move |r| {
                ensure!(r.revision() == revision, "{CHANGED}");
                let (mut open, mut rest) = (HashMap::new(), vec![]);
                for uri in uris {
                    let mut text = None;
                    for g in r.groups.values() {
                        if let Some(doc) = g.document(&uri)? {
                            text = doc["text"].as_str().map(|s| Arc::new(s.to_owned()));
                        }
                    }
                    match text {
                        Some(text) => _ = open.insert(uri, text),
                        None => rest.push(uri),
                    }
                }
                Ok((open, rest))
            })
            .await?;
        let root = self.root.clone();
        let disk = blocking(move || {
            Ok(rest
                .into_iter()
                .filter_map(|uri| {
                    let path = crate::lsp::uri_path(&root, &uri).ok()?;
                    let text = std::fs::read_to_string(path).ok()?;
                    Some((uri, Arc::new(text)))
                })
                .collect::<Vec<_>>())
        })
        .await?;
        out.extend(disk);
        Ok(out)
    }
    /// Ask where uncertain matches lead, within a fixed budget.
    pub async fn settle(&self, src: &Source, target: &Value, audit: &mut Audit) {
        let deadline = Instant::now() + PROBE_BUDGET;
        let sites: Vec<_> = audit.sites.iter().filter(|s| s.probe).cloned().collect();
        let mut answers = vec![];
        for chunk in sites.chunks(4) {
            let mut tasks = tokio::task::JoinSet::new();
            for (i, site) in chunk.iter().cloned().enumerate() {
                let (pool, src, target) = (self.clone(), src.clone(), target.clone());
                tasks.spawn(async move { (i, pool.probe(&src, &target, &site, deadline).await) });
            }
            let mut batch = vec![None; chunk.len()];
            while let Some(done) = tasks.join_next().await {
                if let Ok((i, answer)) = done {
                    batch[i] = answer;
                }
            }
            answers.extend(batch);
        }
        audit.settle(answers);
    }
    async fn probe(
        &self,
        src: &Source,
        target: &Value,
        site: &Site,
        deadline: Instant,
    ) -> Option<Answer> {
        let left = deadline.checked_duration_since(Instant::now())?;
        let ask = async {
            let path = self.root.join(&site.path);
            let file = self.source_in_group(&path, src.group).await.ok()?;
            let start: usize = file
                .text
                .split_inclusive('\n')
                .take(site.line - 1)
                .map(str::len)
                .sum();
            let at = file.encoding.position(&file.text, start + site.column)?;
            let params = json!({"textDocument":{"uri":file.uri},"position":at});
            let request = file.request(self, "textDocument/definition", params);
            let data = request.await.ok()?;
            let rows = match &data {
                Value::Array(rows) => rows.as_slice(),
                Value::Object(_) => std::slice::from_ref(&data),
                _ => &[],
            };
            let same = |row: &Value| {
                let (uri, range) = match row.get("targetUri") {
                    Some(uri) => (uri, &row["targetSelectionRange"]),
                    None => (&row["uri"], &row["range"]),
                };
                uri.as_str()
                    .is_some_and(|u| crate::lsp::uri_key(u) == src.uri)
                    && range["start"]["line"] == target["line"]
            };
            Some(if rows.is_empty() {
                Answer::Nothing
            } else if rows.iter().any(same) {
                Answer::Same
            } else {
                Answer::Other
            })
        };
        tokio::time::timeout(left, ask).await.ok().flatten()
    }
    pub async fn source_in_group(&self, path: &Path, gid: Id) -> Result<Source> {
        let mut s = self.file(path, None, (Some(gid), false, false)).await?;
        Ok(s.remove(0))
    }
    async fn file(&self, path: &Path, srv: Option<&str>, opt: FileOpt) -> Result<Vec<Source>> {
        let ((gid, multi, outline), path, server) = (opt, path.to_owned(), srv.map(str::to_owned));
        let deadline = Instant::now() + Duration::from_secs(5);
        let req = self.call(|r| Ok((r.registry.clone(), r.revision())));
        let (reg, rev) = req.await?;
        let root = self.root.clone();
        let (path, uri, disk, configured, server) = blocking(move || {
            if gid.is_some() {
                let current = crate::lsp::project_file(&root, &path)?;
                ensure!(current == path, "{CHANGED}");
            }
            let (uri, disk) = (file_uri(&path)?, std::fs::read_to_string(&path)?);
            let cfg = gid
                .is_none()
                .then(|| reg.servers_for_file(&path, server.as_deref()));
            Ok((path, uri, disk, cfg, server))
        })
        .await?;
        let waits = self
            .call(move |r| {
                let (mut live, mut text) = (vec![], None);
                for g in r.groups.values() {
                    let Some(d) = g.document(&uri)? else { continue };
                    let buf = d["text"].as_str().ok_or("missing editor text")?;
                    let ok = buf.len() as u64 <= MAX_SOURCE_BYTES;
                    ensure!(ok, "editor buffer exceeds 4 MiB");
                    let same = text.replace(buf).is_none_or(|old| old == buf);
                    ensure!(same, "conflicting editor sessions for {uri}");
                    live.push(g.gid);
                }
                let ok = text.is_some() || r.revisions.lock().unwrap().valid(rev, Some(&uri));
                ensure!(ok, "{CHANGED}");
                let text = Arc::new(text.map_or(disk, str::to_owned));
                let ext = extension(&path).unwrap_or_default();
                let targets = match configured {
                    None => vec![(gid.unwrap(), None)],
                    Some(Ok(s)) => {
                        let mut ids = vec![];
                        let has_p = live.iter().any(|id| r.groups[id].matches(&s.primary));
                        if server.is_none() && !has_p {
                            for &id in &live {
                                if r.role(&r.groups[&id]) == Role::Primary {
                                    ids.push((id, None));
                                }
                            }
                        }
                        if ids.is_empty() {
                            let id = r.select_group(&s.primary, &uri)?;
                            ids.push((id, Some(s.primary.language_id)));
                        }
                        if multi {
                            for a in s.auxiliaries {
                                if !ids.iter().any(|(i, _)| r.groups[i].matches(&a))
                                    && let Ok(id) = r.select_group(&a, &uri)
                                {
                                    ids.push((id, Some(a.language_id)));
                                }
                            }
                            for &id in &live {
                                if !ids.iter().any(|(i, _)| *i == id) {
                                    ids.push((id, None));
                                }
                            }
                        }
                        ids
                    }
                    Some(Err(e)) => {
                        if live.is_empty() || server.is_some() {
                            live.clear();
                            let dir = path.parent().unwrap_or(&r.root);
                            let s = server.as_deref();
                            for g in r.groups.values() {
                                let open = !g.headless() && g.seen.contains_key(&ext);
                                let hit = s.map_or(open, |k| g.server_name() == Some(k));
                                if hit && !g.private && g.covers(dir) {
                                    live.push(g.gid);
                                }
                            }
                        }
                        if live.is_empty() || server.is_some() && live.len() != 1 {
                            return Err(e);
                        }
                        live.into_iter().map(|id| (id, None)).collect()
                    }
                };
                ensure!(multi || targets.len() == 1, "{AMBIGUOUS}");
                let mut waits = vec![];
                for (i, (id, lang)) in targets.into_iter().enumerate() {
                    let g = r.groups.get(&id).ok_or(SESSION)?;
                    let open = g.document(&uri)?.and_then(|d| d["languageId"].as_str());
                    let lang = lang
                        .or_else(|| open.map(str::to_owned))
                        .or_else(|| g.seen.get(&ext).cloned())
                        .unwrap_or_else(|| r.registry.fallback_language_id(&path));
                    let mut src = r.source(g);
                    (src.uri, src.text, src.language_id, src.deadline) =
                        (uri.clone(), text.clone(), lang, (i > 0).then_some(deadline));
                    waits.push(r.groups.get_mut(&id).unwrap().prepare(src, outline));
                }
                Ok(waits)
            })
            .await?;
        collect(waits, true).await
    }
    pub async fn workspace_sources(&self, server: Option<&str>) -> Result<Vec<Source>> {
        let name = server.map(str::to_owned);
        let (waits, reg) = self
            .call(move |r| {
                let mut ids = vec![];
                for g in r.groups.values().filter(|g| !g.private) {
                    let pri = r.role(g) == Role::Primary;
                    if name.as_deref().map_or(pri, |s| g.server_name() == Some(s)) {
                        ids.push(g.gid);
                    }
                }
                if let Some(key) = name {
                    match r.registry.resolve_by_name(&key, None) {
                        Ok(s) => ids = vec![r.select_group(&s, "")?],
                        Err(e) if ids.is_empty() => return Err(e),
                        _ => {}
                    }
                }
                let mut waits = vec![];
                for id in ids {
                    let src = r.source(&r.groups[&id]);
                    waits.push(r.groups.get_mut(&id).unwrap().prepare(src, false));
                }
                Ok((waits, r.registry.clone()))
            })
            .await?;
        if waits.is_empty() {
            let avail = blocking(move || Ok(reg.available())).await?;
            let names: Vec<_> = avail.iter().filter_map(|s| s["name"].as_str()).collect();
            let hint = if names.is_empty() {
                "pass a file 'path'".into()
            } else {
                format!("pass 'path' or 'server' (available: {})", names.join(", "))
            };
            return Err(format!("no language server is running yet; {hint}").into());
        }
        collect(waits, false).await
    }
    pub async fn request(&self, q: Query) -> Result<(Value, i64)> {
        let req =
            self.call(move |r| Ok(r.groups.get_mut(&q.source.group).ok_or(SESSION)?.query(q)));
        receive(req.await?).await
    }
    // A project may have several instances of the same server. Only use
    // telemetry from the group that answered this particular lookup.
    pub async fn reference_coverage(&self, id: Id) -> Result<Value> {
        self.call(move |r| {
            let status = r.groups.get(&id).ok_or(SESSION)?.status();
            Ok(json!({"server":status["server"], "root":status["root"],
                "indexing":status["indexing"], "scope":"active_build",
                "completeness":"unknown"}))
        })
        .await
    }
    pub async fn status(&self, include_available: bool) -> Result<Value> {
        let (mut status, reg) = self
            .call(|r| {
                let (mut srvs, mut sess, mut warn) = (BTreeMap::new(), vec![], BTreeSet::new());
                for g in r.groups.values() {
                    if let Some(key) = g.server_name() {
                        srvs.entry(key).or_insert(g.pid);
                    }
                    sess.push(g.status());
                    for (_, b) in r.groups.range(..g.gid) {
                        warn.extend(r.mismatch(g, b));
                    }
                }
                let mut s = json!({"root":simplified(&r.root),"broker_pid":std::process::id(),
                    "servers":srvs,"sessions":sess});
                if !warn.is_empty() {
                    s["warnings"] = json!(warn);
                }
                Ok((s, r.registry.clone()))
            })
            .await?;
        if include_available {
            status["available"] = json!(blocking(move || Ok(reg.available())).await?);
        }
        Ok(status)
    }
    pub async fn restart(&self, path: Option<&Path>, server: Option<&str>) -> Result<Value> {
        let (p, s) = (path.map(Path::to_owned), server.map(str::to_owned));
        self.call(move |r| r.restart(p.as_deref(), s.as_deref()))
            .await
    }
    pub async fn apply(&self, plan: Plan, feedback: bool) -> Result<Value> {
        let req = self.call(move |r| Ok((r.prepare_apply(&plan)?, plan)));
        let (snap, plan) = req.await?;
        let ((reply, rx), pool) = (oneshot::channel(), self.clone());
        // Keep the edit guard and publication alive even if the client drops its receiver.
        tokio::spawn(async move { _ = reply.send(pool.publish(plan, snap, feedback).await) });
        let (mut result, check) = receive(rx).await?;
        // Never fail or replay a committed edit because diagnostics failed.
        if let Some(check) = check {
            result["feedback"] = check.finish(self).await;
        }
        Ok(result)
    }
    async fn publish(
        &self,
        mut plan: Plan,
        s: Snapshot,
        feedback: bool,
    ) -> Result<(Value, Option<Feedback>)> {
        let editor = s.0;
        let root = self.root.clone();
        let (plan, payload, mut review, audit) = blocking(move || {
            for (uri, text) in s.3 {
                let path = file_path(&uri).ok_or("invalid file URI")?;
                let ok = std::fs::read_to_string(path)? == *text
                    && (uri != plan.source.uri || text == plan.source.text);
                if !ok {
                    let m = format!("stale temporary snapshot for {uri}: file changed during active query, retry");
                    return Err(m.into());
                }
            }
            let payload = plan.validate(&s.1, |uri| s.2.get(uri).copied())?;
            let (review, audit) = plan.review(&root)?;
            Ok((plan, payload, review, audit))
        })
        .await?;
        // Ask while the old name still resolves. Nothing here can change the plan.
        if let Some(mut audit) = audit {
            let target = match &plan.kind {
                crate::edits::Kind::Rename(r) => r.at.clone(),
                _ => Value::Null,
            };
            self.settle(&plan.source, &target, &mut audit).await;
            review.get_or_insert_with(|| json!({}))["audit"] = audit.json(true);
        }
        let check = if feedback && !plan.preview {
            Some(Feedback::capture(self, &plan).await)
        } else {
            None
        };
        let (mut plan, staged) = if !plan.preview && editor.is_none() {
            blocking(move || {
                let staged = plan.stage()?;
                Ok((plan, Some(staged)))
            })
            .await?
        } else {
            (plan, None)
        };
        let out = self
            .call(move |r| {
                let ok = r.revision() == plan.source.revision
                    && !r.groups.values().any(Group::transitioning);
                ensure!(ok, "{CHANGED}");
                let files: Vec<_> = plan.changes.iter().map(|c| c.uri.clone()).collect();
                let edits: usize = plan
                    .changes
                    .iter()
                    .map(|c| c.edits.as_array().map_or(0, Vec::len))
                    .sum();
                let g = r.groups.get_mut(&plan.source.group).ok_or(SESSION)?;
                if plan.preview {
                    return Ok(Ok(payload));
                }
                if let Some(id) = editor {
                    let ok = g.peers.get(&id).is_some_and(Peer::can_edit);
                    ensure!(ok, "editor cannot accept workspace/applyEdit");
                    return Ok(Err(g.apply_edit(id, payload, files, plan.guard.take())));
                }
                let open = r
                    .groups
                    .values()
                    .any(|g| g.peers.values().any(|p| files.iter().any(|u| p.owns(u))));
                ensure!(!open, "cannot write an open file directly");
                staged.unwrap().commit()?;
                let mut rev = r.revisions.lock().unwrap();
                files.iter().for_each(|u| rev.bump(Some(u)));
                drop(rev);
                r.groups
                    .values_mut()
                    .for_each(|g| g.notify_watched_files(&files));
                drop(plan);
                Ok(Ok(
                    json!({"applied":true,"via":"disk","files":files,"edit_count":edits}),
                ))
            })
            .await?;
        let mut result = match out {
            Ok(v) => v,
            Err(wait) => receive(wait).await?,
        };
        if let Some(review) = review {
            result["review"] = review;
        }
        Ok((result, check))
    }
}

type Temp = Vec<(String, Arc<String>)>;
struct Snapshot(Option<Id>, Vec<Option<Value>>, BTreeMap<String, i64>, Temp);
impl Group {
    fn document(&self, key: &str) -> Result<Option<&Value>> {
        for p in self.peers.values() {
            if p.desynced.contains(key) {
                let m = format!(
                    "editor buffer for {key} is out of sync with proxy; save or reopen the file"
                );
                return Err(m.into());
            }
        }
        if self.transitioning() {
            return Err("editor is moving between sessions, retry".into());
        }
        Ok(self.peers.values().find_map(|p| p.open.get(key)))
    }
    fn matches(&self, s: &ResolvedServer) -> bool {
        let opts = s.initialization_options.as_ref().unwrap_or(&Value::Null);
        self.covers(&s.workspace_root)
            && if self.headless() {
                !self.private
                    && same_command(&self.command, &s.command)
                    && self.params["initializationOptions"] == *opts
            } else {
                command_starts_with(&self.command, &s.command)
            }
    }
}
impl Router {
    fn revision(&self) -> u64 {
        self.revisions.lock().unwrap().seq
    }
    fn role(&self, g: &Group) -> Role {
        let spec = self.registry.spec_by_command(&g.command);
        g.role
            .or_else(|| spec.map(|s| s.role))
            .unwrap_or(Role::Primary)
    }
    fn key(&self, g: &Group) -> Option<String> {
        let spec = self.registry.spec_by_command(&g.command);
        let name = g.name.as_deref().or_else(|| spec.map(|s| s.name.as_str()));
        name.or_else(|| g.server_name()).map(str::to_owned)
    }
    fn source(&self, g: &Group) -> Source {
        Source {
            server_name: self.key(g).unwrap_or_else(|| "lsp".into()),
            language_id: String::new(),
            uri: String::new(),
            text: Arc::default(),
            group: g.gid,
            revision: self.revision(),
            encoding: PositionEncoding::Utf16,
            deadline: None,
        }
    }
    fn mismatch(&self, a: &Group, b: &Group) -> Option<String> {
        if a.private || b.private || same_executable(&a.command[0], &b.command[0]) {
            return None;
        }
        let name = self.key(a)?;
        let covers = a.covers(&b.workspace_root) || b.covers(&a.workspace_root);
        if !name.eq_ignore_ascii_case(&self.key(b)?) || !covers {
            return None;
        }
        let pa = simplified(Path::new(&a.command[0]));
        let pb = simplified(Path::new(&b.command[0]));
        let (p0, p1) = if pa <= pb { (pa, pb) } else { (pb, pa) };
        let (d0, d1, env) = (p0.display(), p1.display(), env_var_name(&name));
        let m = format!(
            "structured-tools: {name} is running in separate sessions because clients resolved different executables ({d0} vs {d1}). Align PATH, pass the same binary path in your editor LSP config, or set {env}."
        );
        Some(m)
    }
    pub(super) fn notify_executable_mismatches(&mut self, gid: Id) {
        let mut list = vec![];
        for (&id, b) in &self.groups {
            if let Some(m) = self.mismatch(&self.groups[&gid], b) {
                list.push((id, m));
            }
        }
        for (id, m) in list {
            self.groups.get_mut(&gid).unwrap().warn(&m);
            self.groups.get_mut(&id).unwrap().warn(&m);
        }
    }
    pub(super) fn evict_warm_headless(&mut self) {
        let mut warm = 0usize;
        self.groups
            .values()
            .for_each(|g| warm += usize::from(g.headless() && g.keep_warm && !g.private));
        if warm > 16 {
            let mut idle: Vec<_> = self.groups.values_mut().filter(|g| g.idle()).collect();
            idle.sort_by_key(|g| g.last_used);
            idle.truncate(warm - 16);
            idle.into_iter().for_each(|g| g.keep_warm = false);
        }
    }
    fn start_server(&mut self, s: &ResolvedServer) -> Result<Id> {
        let mut params = lsp::initialize(&s.workspace_root, s.initialization_options.as_ref())?;
        // A headless project has a fixed root. Pyright 1.1.408 waits
        // for a workspace change before applying settings if we advertise
        // dynamic workspace folders, stalling even the first outline.
        if s.name == "pyright-langserver" {
            params["capabilities"]["workspace"]["workspaceFolders"] = json!(false);
        }
        // gopls can return a resolvable edit instead of a command. Keep
        // eager code actions on servers that already provide plain edits.
        if s.name == "gopls" {
            let action = &mut params["capabilities"]["textDocument"]["codeAction"];
            action["dataSupport"] = json!(true);
            action["resolveSupport"] = json!({"properties":["edit"]});
        }
        let gid = self.start(s.command.clone(), params, s.workspace_root.clone(), None)?;
        let g = self.groups.get_mut(&gid).unwrap();
        (g.name, g.role) = (Some(s.name.clone()), Some(s.role));
        Ok(gid)
    }
    fn select_group(&mut self, s: &ResolvedServer, uri: &str) -> Result<Id> {
        let (mut cands, mut opened) = (vec![], None);
        for g in self.groups.values().filter(|g| g.matches(s)) {
            if g.document(uri)?.is_some() {
                let ok = opened.replace(g.gid).is_none();
                ensure!(ok, "conflicting editor sessions for {uri}");
            }
            if !g.private {
                let (r, c) = (&g.workspace_root, g.workspace_root.components().count());
                let same = same_command(&g.command, &s.command);
                cands.push(((!g.headless(), same, *r == s.workspace_root, c), g.gid));
            }
        }
        cands.sort_unstable();
        let id = match (opened, cands.pop()) {
            (Some(id), _) => id,
            (None, Some((r, id))) => {
                ensure!(cands.last().is_none_or(|(o, _)| *o != r), "{AMBIGUOUS}");
                id
            }
            (None, None) => return self.start_server(s),
        };
        let g = self.groups.get_mut(&id).unwrap();
        g.name.get_or_insert_with(|| s.name.clone());
        g.role = Some(s.role);
        Ok(id)
    }
    fn restart(&mut self, path: Option<&Path>, requested: Option<&str>) -> Result<Value> {
        self.registry.clear_cache();
        let server = if let Some(path) = path {
            self.registry.servers_for_file(path, requested)?.primary
        } else {
            let req = requested.ok_or("restart_language_server requires path or server")?;
            let name = self.registry.canonical_name(req).unwrap_or(req);
            let mut roots = BTreeSet::new();
            for g in self.groups.values() {
                if !g.private && g.server_name() == Some(name) {
                    roots.insert(g.workspace_root.as_path());
                }
            }
            if roots.len() > 1 {
                let m = format!(
                    "multiple workspace instances of {name:?} are running; pass 'path' to select one"
                );
                return Err(m.into());
            }
            self.registry.resolve_by_name(req, roots.first().copied())?
        };
        let mut old = vec![];
        for g in self.groups.values().filter(|g| g.matches(&server)) {
            let ok = g.headless();
            ensure!(ok, "cannot restart a language server used by an editor");
            old.push(g.gid);
        }
        let id = self.start_server(&server)?;
        for gid in old {
            self.remove_group(gid, "language server restarted");
        }
        let g = self.groups.get_mut(&id).unwrap();
        g.keep_warm = true;
        Ok(json!({"server":server.name,"pid":g.pid}))
    }
    fn prepare_apply(&self, plan: &Plan) -> Result<Snapshot> {
        ensure!(self.revision() == plan.source.revision, "{CHANGED}");
        let group = self.groups.get(&plan.source.group).ok_or(SESSION)?;
        let (mut owner, mut open, mut vers, mut temp) = (None, vec![], BTreeMap::new(), vec![]);
        let mut keys = BTreeSet::from([&plan.source.uri]);
        for c in &plan.changes {
            keys.insert(&c.uri);
            for g in self.groups.values() {
                for (&id, _) in g.peers.iter().filter(|(_, p)| p.owns(&c.uri)) {
                    ensure!(g.gid == group.gid, "edit target is open in another session");
                    let same = owner.replace(id).is_none_or(|old| old == id);
                    ensure!(same, "multiple editors own these files");
                }
            }
            open.push(group.document(&c.uri)?.cloned());
            if let Some(v) = group.versions.get(&c.uri).and_then(Value::as_i64) {
                vers.insert(c.uri.clone(), v);
            }
        }
        for g in self.groups.values() {
            let ok = !g.transitioning();
            ensure!(ok, "editor buffers are moving between sessions, retry");
            for &uri in &keys {
                if group.document(uri)?.is_none()
                    && let Some(t) = g.temporary.get(uri)
                {
                    temp.push((uri.clone(), t.clone()));
                }
            }
        }
        let editor = owner.or_else(|| match group.peers.first_key_value() {
            Some((&id, p)) if group.peers.len() == 1 && p.can_edit() => Some(id),
            _ => None,
        });
        Ok(Snapshot(editor, open, vers, temp))
    }
}
