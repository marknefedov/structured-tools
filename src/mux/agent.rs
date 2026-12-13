//! MCP calls enter the same event loop as editor frames. A tool binds its
//! authoritative snapshot and group revisions once per invocation.
use super::{
    Event, Group, Handle, Id, Router, command_starts_with,
    group::{OpenDocument, is_single_file_read},
    same_command, same_executable,
};
use crate::{
    Result,
    lsp::{self, MAX_SOURCE_BYTES, PositionEncoding, file_uri, simplified, uri_key},
    registry::{Registry, ResolvedServer, Role},
    tools::{Query, Source},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, oneshot};

pub type Response<T> = oneshot::Sender<Result<T>>;

#[derive(Clone)]
pub struct Pool {
    pub root: Arc<PathBuf>,
    pub edits: Arc<Mutex<()>>,
    pub hub: Handle,
}

impl Pool {
    pub fn new(root: PathBuf, hub: Handle) -> Self {
        Self {
            root: Arc::new(root),
            edits: Arc::default(),
            hub,
        }
    }

    async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Router, Response<T>) + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.hub
            .0
            .send(Event::Action(Box::new(move |router| f(router, reply))))
            .await
            .map_err(|_| "broker stopped")?;
        result
            .await
            .map_err(|_| "language server session stopped before replying")?
    }

    pub async fn source(&self, path: &Path, server: Option<&str>) -> Result<Source> {
        let mut list = self.sources_inner(path, server, false).await?;
        Ok(list.remove(0))
    }

    pub async fn sources(&self, path: &Path, server: Option<&str>) -> Result<Vec<Source>> {
        self.sources_inner(path, server, server.is_none()).await
    }

    pub async fn source_in_group(&self, path: &Path, gid: Id) -> Result<Source> {
        let uri = file_uri(path)?;
        let text = Arc::new(std::fs::read_to_string(path)?);
        let rx = self
            .call(move |router, reply| {
                let res = router.prepare_in_group(gid, uri, text);
                let _ = reply.send(res);
            })
            .await?;
        rx.await
            .map_err(|_| "language server session stopped before replying")?
    }

    pub async fn workspace_sources(&self, server: Option<&str>) -> Result<Vec<Source>> {
        let requested = server.map(str::to_owned);
        let prepared = self
            .call(move |router, reply| {
                let res = router.prepare_workspace(requested.as_deref());
                let _ = reply.send(res);
            })
            .await?;
        let waiters = match prepared {
            WorkspacePrepared::Waiters(w) => w,
            WorkspacePrepared::NoRunning(registry) => {
                let available = tokio::task::spawn_blocking(move || registry.available())
                    .await
                    .unwrap_or_default();
                let names: Vec<String> = available
                    .into_iter()
                    .filter_map(|v| v["name"].as_str().map(str::to_owned))
                    .collect();
                let hint = if names.is_empty() {
                    "pass a file `path`".to_owned()
                } else {
                    format!("pass `path` or `server` (available: {})", names.join(", "))
                };
                return Err(format!("no language server is running yet; {hint}").into());
            }
        };
        let mut out = vec![];
        let mut first_err = None;
        for rx in waiters {
            match rx.await {
                Ok(Ok(src)) => out.push(src),
                Ok(Err(e)) => {
                    first_err.get_or_insert(e);
                }
                Err(_) => {
                    first_err.get_or_insert_with(|| {
                        "language server session stopped before replying".into()
                    });
                }
            }
        }
        if out.is_empty() {
            return Err(first_err.unwrap_or_else(|| "no language server available".into()));
        }
        Ok(out)
    }

    async fn sources_inner(
        &self,
        path: &Path,
        server: Option<&str>,
        include_auxiliaries: bool,
    ) -> Result<Vec<Source>> {
        let uri = file_uri(path)?;
        let disk_text = Arc::new(std::fs::read_to_string(path)?);
        let path_owned = path.to_path_buf();
        let requested = server.map(str::to_owned);
        let waiters = self
            .call(move |router, reply| {
                let res = router.prepare_for_file(
                    &path_owned,
                    uri,
                    disk_text,
                    requested.as_deref(),
                    include_auxiliaries,
                );
                let _ = reply.send(res);
            })
            .await?;

        let mut sources = Vec::with_capacity(waiters.len());
        let mut primary_err = None;
        for (idx, rx) in waiters.into_iter().enumerate() {
            let res = rx
                .await
                .map_err(|_| "language server session stopped before replying".into())
                .and_then(|r| r);
            match res {
                Ok(src) => sources.push(src),
                Err(err) if idx == 0 => {
                    primary_err = Some(err);
                    break;
                }
                Err(_) => {}
            }
        }
        if let Some(err) = primary_err {
            return Err(err);
        }
        ensure!(!sources.is_empty(), "no language server available");
        Ok(sources)
    }

    pub async fn request(&self, q: Query) -> Result<(Value, i64)> {
        self.call(
            move |router, reply| match router.bound_for_query(&q.source, q.method) {
                Ok(group) => group.query(q, reply),
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
        )
        .await
    }

    pub async fn status(&self, include_available: bool) -> Result<Value> {
        let (mut status, registry) = self
            .call(move |router, reply| {
                let mut servers = BTreeMap::new();
                let mut sessions = vec![];
                for group in router.groups.values() {
                    if let Some(key) = group.server_name() {
                        servers.entry(key.to_owned()).or_insert(group.pid);
                    }
                    sessions.push(group.status());
                }
                let warnings = router.executable_mismatch_warnings();
                let mut status = json!({
                    "root": simplified(&router.root),
                    "broker_pid": std::process::id(),
                    "servers": servers,
                    "sessions": sessions,
                });
                if !warnings.is_empty() {
                    status["warnings"] = json!(warnings);
                }
                let reg = include_available.then(|| Arc::clone(&router.registry));
                let _ = reply.send(Ok((status, reg)));
            })
            .await?;
        if let Some(registry) = registry {
            let available = tokio::task::spawn_blocking(move || registry.available())
                .await
                .map_err(|e| format!("failed to query available servers: {e}"))?;
            status["available"] = json!(available);
        }
        Ok(status)
    }

    pub async fn restart(&self, path: Option<&Path>, server: Option<&str>) -> Result<Value> {
        let path = path.map(Path::to_path_buf);
        let requested = server.map(str::to_owned);
        self.call(move |router, reply| {
            let _ = reply.send(router.restart(path.as_deref(), requested.as_deref()));
        })
        .await
    }

    pub async fn apply(&self, plan: crate::edits::Plan) -> Result<Value> {
        let prepared = self
            .call(move |router, reply| {
                let res = router.prepare_apply(plan);
                let _ = reply.send(res);
            })
            .await?;
        match prepared {
            PreparedApply::Preview(payload) => Ok(payload),
            PreparedApply::Editor(rx) => rx
                .await
                .map_err(|_| "language server session stopped before replying")?,
            PreparedApply::Disk(plan) => {
                let files: Vec<String> = plan.changes.iter().map(|c| c.uri.clone()).collect();
                let (plan, published) = tokio::task::spawn_blocking(move || {
                    let res = plan.publish();
                    (plan, res)
                })
                .await
                .map_err(|e| format!("failed to publish edits: {e}"))?;
                published?;
                let notify_files = files.clone();
                let _ = self
                    .call(move |router, reply| {
                        router.notify_disk_published(&notify_files);
                        let _ = reply.send(Ok(()));
                    })
                    .await;
                drop(plan);
                Ok(json!({"applied":true,"via":"disk","files":files}))
            }
        }
    }
}

enum WorkspacePrepared {
    Waiters(Vec<oneshot::Receiver<Result<Source>>>),
    NoRunning(Arc<Registry>),
}

enum PreparedApply {
    Preview(Value),
    Editor(oneshot::Receiver<Result<Value>>),
    Disk(crate::edits::Plan),
}

const MAX_WARM_HEADLESS_GROUPS: usize = 16;

struct OpenGroup {
    gid: Id,
    name: String,
    text: String,
    language_id: Option<String>,
    role: Role,
}

enum Target {
    Live {
        gid: Id,
        server_name: String,
        language_id: String,
    },
    Configured(ResolvedServer),
}

impl Router {
    fn group_server_key(&self, g: &Group) -> Option<String> {
        g.agent
            .name
            .clone()
            .or_else(|| {
                self.registry
                    .spec_by_executable(Path::new(&g.command[0]))
                    .map(|s| s.name.clone())
            })
            .or_else(|| g.server_name().map(str::to_owned))
    }

    fn mismatch_warning(&self, a: &Group, b: &Group) -> Option<String> {
        if a.private || b.private || same_executable(&a.command[0], &b.command[0]) {
            return None;
        }
        let key_a = self.group_server_key(a)?;
        let key_b = self.group_server_key(b)?;
        if !key_a.eq_ignore_ascii_case(&key_b) {
            return None;
        }
        if !(a.covers(&b.workspace_root) || b.covers(&a.workspace_root)) {
            return None;
        }
        let env_var = crate::registry::env_var_name(&key_a);
        let exe_a = simplified(Path::new(&a.command[0]));
        let exe_b = simplified(Path::new(&b.command[0]));
        let (first, second) = if exe_a.as_os_str() <= exe_b.as_os_str() {
            (exe_a, exe_b)
        } else {
            (exe_b, exe_a)
        };
        Some(format!(
            "structured-tools: {key_a} is running in separate sessions because clients resolved different executables ({} vs {}). Align PATH, pass the same binary path in your editor LSP config, or set {env_var}.",
            first.display(),
            second.display(),
        ))
    }

    pub(super) fn executable_mismatch_warnings(&self) -> Vec<String> {
        let groups: Vec<&Group> = self.groups.values().collect();
        let mut warnings = vec![];
        for (i, a) in groups.iter().enumerate() {
            for b in &groups[i + 1..] {
                if let Some(msg) = self.mismatch_warning(a, b)
                    && !warnings.contains(&msg)
                {
                    warnings.push(msg);
                }
            }
        }
        warnings
    }

    pub(super) fn notify_executable_mismatches(&mut self, gid: Id) {
        let Some(target) = self.groups.get(&gid) else {
            return;
        };
        let mut notifications = vec![];
        for (&other_id, other) in &self.groups {
            if other_id == gid {
                continue;
            }
            if let Some(msg) = self.mismatch_warning(target, other) {
                notifications.push((other_id, msg));
            }
        }
        for (other_id, msg) in notifications {
            if let Some(g) = self.groups.get_mut(&gid) {
                g.warn(msg.clone());
            }
            if let Some(g) = self.groups.get_mut(&other_id) {
                g.warn(msg);
            }
        }
    }

    fn group_matches_server(g: &Group, server: &ResolvedServer) -> bool {
        if g.headless() {
            !g.private
                && same_command(&g.command, &server.command)
                && g.covers(&server.workspace_root)
                && g.upstream_params["initializationOptions"]
                    == *server
                        .initialization_options
                        .as_ref()
                        .unwrap_or(&Value::Null)
        } else {
            command_starts_with(&g.command, &server.command) && g.covers(&server.workspace_root)
        }
    }

    pub(super) fn evict_warm_headless(&mut self) {
        loop {
            let warm_count = self
                .groups
                .values()
                .filter(|g| g.headless() && g.agent.keep_warm && !g.private)
                .count();
            if warm_count <= MAX_WARM_HEADLESS_GROUPS {
                break;
            }
            let Some(victim) = self
                .groups
                .values()
                .filter(|g| g.is_idle_warm_headless())
                .min_by_key(|g| g.agent.last_used)
                .map(|g| g.gid)
            else {
                break;
            };
            if let Some(group) = self.groups.get_mut(&victim) {
                group.agent.keep_warm = false;
            }
        }
    }

    fn prepare_in_group(
        &mut self,
        gid: Id,
        uri: String,
        disk_text: Arc<String>,
    ) -> Result<oneshot::Receiver<Result<Source>>> {
        let g = self.groups.get(&gid).ok_or("session changed, retry")?;
        ensure!(
            !g.transitioning(),
            "editor is moving between sessions, retry"
        );
        let name = g.server_name().unwrap_or("lsp").to_owned();
        let (text, language_id) = match g.document(&uri) {
            Some(OpenDocument::Unsynced) => {
                return Err(format!(
                    "editor buffer for {uri} is out of sync with proxy; save or reopen the file"
                )
                .into());
            }
            Some(OpenDocument::Synced(doc)) => {
                let t = doc["text"].as_str().ok_or("missing editor text")?;
                ensure!(
                    t.len() as u64 <= MAX_SOURCE_BYTES,
                    "editor buffer exceeds 4 MiB"
                );
                let l = doc["languageId"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "plaintext".into());
                (Arc::new(t.to_owned()), l)
            }
            None => {
                let l = self.registry.fallback_language_id(
                    &lsp::file_path(&uri).unwrap_or_else(|| PathBuf::from("file")),
                );
                (disk_text, l)
            }
        };
        let src = Source {
            server_name: name,
            language_id,
            uri,
            text,
            group: 0,
            revision: 0,
            encoding: PositionEncoding::Utf16,
        };
        let (tx, rx) = oneshot::channel();
        self.groups.get_mut(&gid).unwrap().prepare(src, tx);
        Ok(rx)
    }

    fn prepare_workspace(&mut self, requested: Option<&str>) -> Result<WorkspacePrepared> {
        let mut gids: Vec<(Id, String, Option<Role>)> = vec![];
        if let Some(req) = requested {
            match self.registry.resolve_by_name(req, None) {
                Ok(resolved) => {
                    let gid = self.select_group(&resolved, "")?;
                    gids.push((gid, resolved.name, Some(resolved.role)));
                }
                Err(reg_err) => {
                    for g in self.groups.values() {
                        if !g.private && g.server_name() == Some(req) {
                            gids.push((g.gid, req.to_owned(), g.agent.role));
                        }
                    }
                    if gids.is_empty() {
                        return Err(reg_err);
                    }
                }
            }
        } else {
            for g in self.groups.values() {
                if g.private {
                    continue;
                }
                let spec = self.registry.spec_by_executable(Path::new(&g.command[0]));
                let role = g
                    .agent
                    .role
                    .or_else(|| spec.map(|s| s.role))
                    .unwrap_or(Role::Primary);
                if role == Role::Primary {
                    let name = g
                        .agent
                        .name
                        .clone()
                        .or_else(|| spec.map(|s| s.name.clone()))
                        .or_else(|| g.server_name().map(str::to_owned))
                        .unwrap_or_else(|| "lsp".to_owned());
                    gids.push((g.gid, name, Some(role)));
                }
            }
            if gids.is_empty() {
                return Ok(WorkspacePrepared::NoRunning(Arc::clone(&self.registry)));
            }
        }
        let mut receivers = Vec::with_capacity(gids.len());
        for (gid, name, role) in gids {
            let (tx, rx) = oneshot::channel();
            let src = Source {
                server_name: name,
                language_id: String::new(),
                uri: String::new(),
                text: Arc::new(String::new()),
                group: 0,
                revision: 0,
                encoding: PositionEncoding::Utf16,
            };
            let g = self.groups.get_mut(&gid).unwrap();
            if g.agent.role.is_none() {
                g.agent.role = role;
            }
            g.prepare(src, tx);
            receivers.push(rx);
        }
        Ok(WorkspacePrepared::Waiters(receivers))
    }

    fn prepare_for_file(
        &mut self,
        path: &Path,
        uri: String,
        disk_text: Arc<String>,
        requested: Option<&str>,
        include_auxiliaries: bool,
    ) -> Result<Vec<oneshot::Receiver<Result<Source>>>> {
        let mut open_groups = vec![];
        for g in self.groups.values() {
            match g.document(&uri) {
                Some(OpenDocument::Unsynced) => {
                    return Err(format!(
                        "editor buffer for {uri} is out of sync with proxy; save or reopen the file"
                    )
                    .into());
                }
                Some(OpenDocument::Synced(doc)) => {
                    let text = doc["text"].as_str().ok_or("missing editor text")?;
                    ensure!(
                        text.len() as u64 <= MAX_SOURCE_BYTES,
                        "editor buffer exceeds 4 MiB"
                    );
                    let language_id = doc["languageId"].as_str().map(str::to_owned);
                    let spec = self.registry.spec_by_executable(Path::new(&g.command[0]));
                    let name = g
                        .agent
                        .name
                        .clone()
                        .or_else(|| spec.map(|s| s.name.clone()))
                        .or_else(|| g.server_name().map(str::to_owned))
                        .unwrap_or_else(|| "lsp".to_owned());
                    let role = g
                        .agent
                        .role
                        .or_else(|| spec.map(|s| s.role))
                        .unwrap_or(Role::Primary);
                    open_groups.push(OpenGroup {
                        gid: g.gid,
                        name,
                        text: text.to_owned(),
                        language_id,
                        role,
                    });
                }
                None => {}
            }
        }

        // Reject conflicting live editor buffers; establish ONE canonical snapshot for all servers.
        let mut expected_buf: Option<&str> = None;
        for open in &open_groups {
            if let Some(prev) = expected_buf {
                ensure!(prev == open.text, "conflicting editor sessions for {uri}");
            } else {
                expected_buf = Some(open.text.as_str());
            }
        }
        let authoritative_text = expected_buf
            .map(|t| Arc::new(t.to_owned()))
            .unwrap_or(disk_text);

        let targets = self.plan_targets(path, &open_groups, requested, include_auxiliaries)?;
        let mut receivers = Vec::with_capacity(targets.len());
        for (idx, target) in targets.into_iter().enumerate() {
            let resolved = match target {
                Target::Live {
                    gid,
                    server_name,
                    language_id,
                } => {
                    if self.groups[&gid].transitioning() {
                        if idx == 0 {
                            return Err("editor is moving between sessions, retry".into());
                        }
                        continue;
                    }
                    Ok((gid, server_name, language_id, None))
                }
                Target::Configured(server) => {
                    let role = server.role;
                    self.select_group(&server, &uri)
                        .map(|gid| (gid, server.name, server.language_id, Some(role)))
                }
            };
            let (gid, server_name, language_id, role) = match resolved {
                Ok(v) => v,
                Err(e) if idx == 0 => return Err(e),
                Err(_) => continue,
            };
            let src = Source {
                server_name,
                language_id,
                uri: uri.clone(),
                text: Arc::clone(&authoritative_text),
                group: 0,
                revision: 0,
                encoding: PositionEncoding::Utf16,
            };
            let (tx, rx) = oneshot::channel();
            let g = self.groups.get_mut(&gid).unwrap();
            if let Some(role) = role {
                g.agent.role = Some(role);
            }
            g.prepare(src, tx);
            receivers.push(rx);
        }
        Ok(receivers)
    }

    fn plan_targets(
        &self,
        path: &Path,
        open_groups: &[OpenGroup],
        requested: Option<&str>,
        include_auxiliaries: bool,
    ) -> Result<Vec<Target>> {
        match self.registry.servers_for_file(path, requested) {
            Ok(file_servers) => {
                let mut targets = vec![];
                let mut selected_gids: HashSet<Id> = HashSet::new();
                let mut selected_configs: Vec<ResolvedServer> = vec![];
                let same_config = |a: &ResolvedServer, b: &ResolvedServer| {
                    a.command == b.command
                        && a.workspace_root == b.workspace_root
                        && a.initialization_options == b.initialization_options
                };

                let primary_has_open = open_groups.iter().any(|o| {
                    self.groups
                        .get(&o.gid)
                        .is_some_and(|g| Self::group_matches_server(g, &file_servers.primary))
                });
                // Only non-auxiliary live editor sessions can adopt as primary when registry primary isn't open.
                let adoptable_open: Vec<&OpenGroup> = open_groups
                    .iter()
                    .filter(|o| o.role != Role::Auxiliary)
                    .collect();

                if requested.is_none() && !adoptable_open.is_empty() && !primary_has_open {
                    if adoptable_open.len() > 1 && !include_auxiliaries {
                        let names: Vec<_> =
                            adoptable_open.iter().map(|o| o.name.as_str()).collect();
                        return Err(format!(
                            "ambiguous live language server sessions ({}); pass \"server\": \"<name>\"",
                            names.join(", ")
                        )
                        .into());
                    }
                    for open in adoptable_open {
                        selected_gids.insert(open.gid);
                        targets.push(Target::Live {
                            gid: open.gid,
                            server_name: open.name.clone(),
                            language_id: open
                                .language_id
                                .clone()
                                .unwrap_or_else(|| file_servers.primary.language_id.clone()),
                        });
                        if !include_auxiliaries {
                            break;
                        }
                    }
                } else {
                    selected_configs.push(file_servers.primary.clone());
                    targets.push(Target::Configured(file_servers.primary));
                }

                if include_auxiliaries {
                    for aux in file_servers.auxiliaries {
                        let already_live = selected_gids.iter().any(|gid| {
                            self.groups
                                .get(gid)
                                .is_some_and(|g| Self::group_matches_server(g, &aux))
                        });
                        if !already_live && !selected_configs.iter().any(|c| same_config(c, &aux)) {
                            selected_configs.push(aux.clone());
                            targets.push(Target::Configured(aux));
                        }
                    }
                    for open in open_groups {
                        let matches_configured = self.groups.get(&open.gid).is_some_and(|g| {
                            selected_configs
                                .iter()
                                .any(|cfg| Self::group_matches_server(g, cfg))
                        });
                        if !selected_gids.contains(&open.gid) && !matches_configured {
                            selected_gids.insert(open.gid);
                            targets.push(Target::Live {
                                gid: open.gid,
                                server_name: open.name.clone(),
                                language_id: open
                                    .language_id
                                    .clone()
                                    .unwrap_or_else(|| self.registry.fallback_language_id(path)),
                            });
                        }
                    }
                }
                Ok(targets)
            }
            Err(reg_err) => {
                if let Some(req) = requested {
                    let dir = path.parent().unwrap_or(&self.root);
                    let mut matches: Vec<&Group> = self
                        .groups
                        .values()
                        .filter(|g| !g.private && g.server_name() == Some(req) && g.covers(dir))
                        .collect();
                    if matches.len() == 1 {
                        let g = matches.remove(0);
                        return Ok(vec![Target::Live {
                            gid: g.gid,
                            server_name: req.to_owned(),
                            language_id: self.registry.fallback_language_id(path),
                        }]);
                    }
                    return Err(reg_err);
                }

                if !open_groups.is_empty() {
                    if open_groups.len() > 1 && !include_auxiliaries {
                        let names: Vec<_> = open_groups.iter().map(|o| o.name.as_str()).collect();
                        return Err(format!(
                            "ambiguous live language server sessions ({}); pass \"server\": \"<name>\"",
                            names.join(", ")
                        )
                        .into());
                    }
                    return Ok(open_groups
                        .iter()
                        .map(|open| Target::Live {
                            gid: open.gid,
                            server_name: open.name.clone(),
                            language_id: open
                                .language_id
                                .clone()
                                .unwrap_or_else(|| self.registry.fallback_language_id(path)),
                        })
                        .collect());
                }

                // Zero-config adoption for closed sibling files matching a live editor's seen languages.
                if let Some(ext) = path
                    .extension()
                    .or_else(|| path.file_name())
                    .and_then(|s| s.to_str())
                    .map(str::to_ascii_lowercase)
                {
                    let dir = path.parent().unwrap_or(&self.root);
                    let matches: Vec<(&Group, String)> = self
                        .groups
                        .values()
                        .filter(|g| !g.headless() && !g.private && g.covers(dir))
                        .filter_map(|g| g.seen_languages.get(&ext).map(|lang| (g, lang.clone())))
                        .collect();
                    if !matches.is_empty() {
                        if matches.len() > 1 && !include_auxiliaries {
                            let names: Vec<_> = matches
                                .iter()
                                .filter_map(|(g, _)| g.server_name())
                                .collect();
                            return Err(format!(
                                "ambiguous language server sessions ({}); pass \"server\": \"<name>\"",
                                names.join(", ")
                            )
                            .into());
                        }
                        return Ok(matches
                            .into_iter()
                            .map(|(g, lang)| Target::Live {
                                gid: g.gid,
                                server_name: g.server_name().unwrap_or("lsp").to_owned(),
                                language_id: lang,
                            })
                            .collect());
                    }
                }

                Err(reg_err)
            }
        }
    }

    fn select_group(&mut self, server: &ResolvedServer, uri: &str) -> Result<Id> {
        ensure!(
            !self
                .groups
                .values()
                .any(|g| Self::group_matches_server(g, server) && g.transitioning()),
            "editor is moving between sessions, retry"
        );
        let mut candidates = vec![];
        let mut opened = None;
        for g in self.groups.values() {
            if !uri.is_empty() && g.document(uri).is_some() && Self::group_matches_server(g, server)
            {
                ensure!(
                    opened.replace(g.gid).is_none(),
                    "conflicting editor sessions for {uri}"
                );
            }
            if !g.private
                && Self::group_matches_server(g, server)
                && g.covers(&server.workspace_root)
            {
                candidates.push(g);
            }
        }
        let gid = if let Some(gid) = opened {
            gid
        } else if candidates.is_empty() {
            let gid = self.start(
                server.command.clone(),
                lsp::initialize(
                    &server.workspace_root,
                    server.initialization_options.as_ref(),
                )?,
                false,
                server.workspace_root.clone(),
                None,
            )?;
            self.groups.get_mut(&gid).unwrap().agent.name = Some(server.name.clone());
            gid
        } else {
            let rank = |g: &&Group| {
                (
                    !g.headless(),
                    same_command(&g.command, &server.command),
                    g.workspace_root == server.workspace_root,
                    g.workspace_root.components().count(),
                )
            };
            let best = candidates.iter().copied().max_by_key(rank).unwrap();
            let tied: Vec<_> = candidates
                .iter()
                .filter(|g| rank(g) == rank(&best))
                .filter_map(|g| g.server_name())
                .collect();
            ensure!(
                tied.len() == 1,
                "ambiguous language server sessions ({}); pass \"server\": \"<name>\"",
                tied.join(", ")
            );
            best.gid
        };
        Ok(gid)
    }

    fn bound(&mut self, src: &Source) -> Result<&mut Group> {
        let group = self
            .groups
            .get_mut(&src.group)
            .ok_or("session changed, retry")?;
        ensure!(
            group.agent.revision == src.revision,
            "editor state changed during lookup, retry"
        );
        Ok(group)
    }

    fn bound_for_query(&mut self, src: &Source, method: &str) -> Result<&mut Group> {
        if is_single_file_read(method) && !src.uri.is_empty() {
            let group = self
                .groups
                .get_mut(&src.group)
                .ok_or("session changed, retry")?;
            ensure!(
                !group.transitioning() && group.doc_revision_valid(&src.uri, src.revision),
                "editor state changed during lookup, retry"
            );
            return Ok(group);
        }
        self.bound(src)
    }

    fn restart(&mut self, path: Option<&Path>, requested: Option<&str>) -> Result<Value> {
        self.registry.clear_cache();
        let server = match (path, requested) {
            (Some(p), req) => self.registry.servers_for_file(p, req)?.primary,
            (None, Some(req)) => {
                let canon = self.registry.canonical_name(req).unwrap_or(req);
                let mut active_roots: Vec<PathBuf> = self
                    .groups
                    .values()
                    .filter(|g| !g.private && g.server_name() == Some(canon))
                    .map(|g| g.workspace_root.clone())
                    .collect();
                active_roots.sort();
                active_roots.dedup();
                ensure!(
                    active_roots.len() <= 1,
                    "multiple workspace instances of {canon:?} are running; pass 'path' to select one"
                );
                self.registry
                    .resolve_by_name(req, active_roots.first().map(PathBuf::as_path))?
            }
            (None, None) => return Err("restart_language_server requires path or server".into()),
        };
        ensure!(
            !self
                .groups
                .values()
                .any(|g| !g.headless() && Self::group_matches_server(g, &server)),
            "cannot restart a language server used by an editor"
        );
        let gid = self.start(
            server.command.clone(),
            lsp::initialize(
                &server.workspace_root,
                server.initialization_options.as_ref(),
            )?,
            false,
            server.workspace_root.clone(),
            None,
        )?;
        let name = server.name.clone();
        let role = server.role;
        // Preserve ALL attached editor sessions (`!g.headless()`) even if names collide.
        self.groups
            .retain(|&id, g| id == gid || !g.headless() || !Self::group_matches_server(g, &server));
        let group = self.groups.get_mut(&gid).unwrap();
        group.agent.name = Some(name.clone());
        group.agent.role = Some(role);
        group.agent.keep_warm = true;
        Ok(json!({"server": name, "pid": group.pid}))
    }

    fn check_temporary_snapshot(
        &self,
        uri: &str,
        key: &str,
        expected_source: Option<&str>,
    ) -> Result<()> {
        let canon = lsp::file_path(uri).and_then(|p| p.canonicalize().ok());
        let mut disk_text: Option<String> = None;
        for group in self.groups.values() {
            let covers = canon.as_ref().is_none_or(|p| group.covers(p));
            if !covers {
                continue;
            }
            if let Some(temp_text) = group.temporary_text(key) {
                if let Some(expected) = expected_source {
                    ensure!(
                        temp_text.as_str() == expected,
                        "stale temporary snapshot for {uri}: file changed during active query, retry"
                    );
                }
                let current = match &disk_text {
                    Some(text) => text.as_str(),
                    None => {
                        let path = canon
                            .as_ref()
                            .ok_or_else(|| format!("invalid file URI {uri}"))?;
                        disk_text = Some(std::fs::read_to_string(path)?);
                        disk_text.as_deref().unwrap()
                    }
                };
                ensure!(
                    current == temp_text.as_str(),
                    "stale temporary snapshot for {uri}: file on disk changed during active query, retry"
                );
            }
        }
        Ok(())
    }

    fn prepare_apply(&mut self, mut plan: crate::edits::Plan) -> Result<PreparedApply> {
        ensure!(
            !self.groups.values().any(Group::transitioning),
            "editor buffers are moving between sessions, retry"
        );
        let mut owner: Option<Id> = None;
        let mut open = vec![];
        self.bound(&plan.source)?;
        if !plan.source.uri.is_empty()
            && self.groups[&plan.source.group]
                .document(&plan.source.uri)
                .is_none()
        {
            self.check_temporary_snapshot(
                &plan.source.uri,
                &plan.source.uri,
                Some(plan.source.text.as_str()),
            )?;
        }
        for change in &plan.changes {
            let key = uri_key(&change.uri);
            for group in self.groups.values() {
                for id in group.owners(&key) {
                    ensure!(
                        group.gid == plan.source.group,
                        "edit target is open in another session"
                    );
                    ensure!(
                        owner.is_none_or(|old| old == id),
                        "multiple editors own these files"
                    );
                    owner = Some(id);
                }
            }
            match self.groups[&plan.source.group].document(&key) {
                Some(OpenDocument::Unsynced) => {
                    return Err(format!(
                        "editor buffer for {} is out of sync with proxy; save or reopen the file",
                        change.uri
                    )
                    .into());
                }
                Some(OpenDocument::Synced(doc)) => open.push(Some(doc.clone())),
                None => {
                    let expected = (key == plan.source.uri).then_some(plan.source.text.as_str());
                    self.check_temporary_snapshot(&change.uri, &key, expected)?;
                    open.push(None);
                }
            }
        }
        let group = self.bound(&plan.source)?;
        group.touch();
        let payload = plan.validate(&open, |uri| group.version(uri))?;
        if plan.preview {
            return Ok(PreparedApply::Preview(payload));
        }
        if let Some(id) = group.edit_target(owner)? {
            let files = plan.changes.iter().map(|c| c.uri.clone()).collect();
            let guard = plan.guard.take();
            let (tx, rx) = oneshot::channel();
            group.apply_edit(id, payload, files, guard, tx);
            return Ok(PreparedApply::Editor(rx));
        }
        ensure!(owner.is_none(), "cannot write an open file directly");
        Ok(PreparedApply::Disk(plan))
    }

    fn notify_disk_published(&mut self, files: &[String]) {
        let resolved: Vec<(&String, Option<PathBuf>, String)> = files
            .iter()
            .map(|uri| {
                let canon = lsp::file_path(uri).and_then(|p| p.canonicalize().ok());
                let key = uri_key(uri);
                (uri, canon, key)
            })
            .collect();
        for group in self.groups.values_mut() {
            let covered: Vec<(&String, &String)> = resolved
                .iter()
                .filter(|(_, canon, _)| canon.as_ref().is_some_and(|p| group.covers(p)))
                .map(|(uri, _, key)| (*uri, key))
                .collect();
            if covered.is_empty() {
                continue;
            }
            if group.headless() && group.is_initialized() {
                let uris: Vec<String> = covered.iter().map(|(u, _)| (*u).clone()).collect();
                group.notify_watched_files(&uris);
            } else {
                for (_, key) in covered {
                    if group.temporary_text(key).is_some() {
                        group.release_agent_document(key);
                        group.bump_doc_revision(key);
                    }
                }
            }
        }
    }
}
