//! MCP calls enter the same event loop as editor frames. A tool binds its
//! source to a group and revision once, even when it makes several LSP calls.
use super::{Event, Group, Handle, Id, Router};
use crate::{
    Result, lsp,
    tools::{Language, Query, Source, simplified, uri_key},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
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

    pub async fn source(&self, path: &Path) -> Result<Source> {
        let source = Source::load(path)?;
        let command = command(source.language)?;
        self.call(
            move |router, reply| match router.select(&command, &source.uri) {
                Ok(group) => group.prepare(source, reply),
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
        )
        .await
    }

    pub async fn request(&self, q: Query) -> Result<(Value, i64)> {
        self.call(move |router, reply| match router.bound(&q.source) {
            Ok(group) => group.query(q, reply),
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        })
        .await
    }

    pub async fn status(&self) -> Result<Value> {
        self.call(|router, reply| {
            let mut servers = BTreeMap::new();
            let mut sessions = vec![];
            for group in router.groups.values() {
                if let Some(key) = group.server_name() {
                    servers.entry(key).or_insert(group.pid);
                }
                sessions.push(group.status());
            }
            let status = json!({
                "root":simplified(&router.root),
                "broker_pid":std::process::id(),
                "servers":servers,
                "sessions":sessions
            });
            let _ = reply.send(Ok(status));
        })
        .await
    }

    pub async fn restart(&self, lang: &Language) -> Result<Value> {
        let command = command(*lang)?;
        let server = lang.server;
        self.call(move |router, reply| {
            let _ = reply.send(router.restart(command, server));
        })
        .await
    }

    pub async fn apply(&self, plan: crate::edits::Plan) -> Result<Value> {
        self.call(move |router, reply| router.apply(plan, reply))
            .await
    }
}

fn command(lang: Language) -> Result<Vec<OsString>> {
    let program = lsp::executable(lang.server)?;
    Ok(std::iter::once(program.into_os_string())
        .chain(lang.args.iter().map(OsString::from))
        .collect())
}

impl Router {
    fn select(&mut self, command: &[OsString], uri: &str) -> Result<&mut Group> {
        ensure!(
            !self
                .groups
                .values()
                .any(|g| g.command[0] == command[0] && g.transitioning()),
            "editor is moving between sessions, retry"
        );
        let mut candidates = vec![];
        let mut opened = None;
        for g in self.groups.values() {
            if g.document(uri).is_some() {
                ensure!(
                    opened.replace(g.gid).is_none(),
                    "conflicting editor sessions for {uri}"
                );
                ensure!(
                    g.command[0] == command[0],
                    "open buffer uses a different language server"
                );
            }
            if g.command[0] == command[0] && g.covers(&self.root) {
                candidates.push(g);
            }
        }
        let gid = if let Some(gid) = opened {
            gid
        } else if candidates.is_empty() {
            self.start(command.to_vec(), lsp::initialize(&self.root)?, false)?
        } else {
            // Prefer a live editor and exact arguments. Do not silently
            // pick a workspace if two equally good configurations exist.
            let rank = |g: &&Group| (!g.headless(), g.command == command);
            let best = candidates.iter().copied().max_by_key(rank).unwrap();
            ensure!(
                candidates.iter().filter(|g| rank(g) == rank(&best)).count() == 1,
                "ambiguous language server sessions"
            );
            best.gid
        };
        Ok(self.groups.get_mut(&gid).unwrap())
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

    fn restart(&mut self, command: Vec<OsString>, server: &'static str) -> Result<Value> {
        ensure!(
            !self
                .groups
                .values()
                .any(|g| g.command[0] == command[0] && !g.headless()),
            "cannot restart a language server used by an editor"
        );
        let gid = self.start(command.clone(), lsp::initialize(&self.root)?, false)?;
        self.groups.retain(|&id, g| {
            id == gid || (g.command != command && g.agent.language != Some(server))
        });
        let group = self.groups.get_mut(&gid).unwrap();
        group.agent.language = Some(server);
        Ok(json!({"server":server,"pid":group.pid}))
    }

    fn apply(&mut self, mut plan: crate::edits::Plan, reply: Response<Value>) {
        match self.prepare_apply(&mut plan) {
            Ok((Some(id), payload)) => {
                self.groups
                    .get_mut(&plan.source.group)
                    .unwrap()
                    .apply_edit(id, payload, reply);
            }
            Ok((None, result)) => {
                let _ = reply.send(Ok(result));
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
    }

    fn prepare_apply(&mut self, plan: &mut crate::edits::Plan) -> Result<(Option<Id>, Value)> {
        ensure!(
            !self.groups.values().any(Group::transitioning),
            "editor buffers are moving between sessions, retry"
        );
        let mut owner: Option<Id> = None;
        let mut open = vec![];
        self.bound(&plan.source)?;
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
            open.push(self.groups[&plan.source.group].document(&key).cloned());
        }
        let group = self.bound(&plan.source)?;
        let payload = plan.validate(&open, |uri| group.version(uri))?;
        if plan.preview {
            return Ok((None, payload));
        }
        if let Some(id) = group.edit_target(owner)? {
            return Ok((Some(id), payload));
        }
        ensure!(owner.is_none(), "cannot write an open file directly");
        plan.publish()?;
        Ok((
            None,
            json!({"applied":true,"via":"disk","files":plan.changes.iter().map(|c|&c.uri).collect::<Vec<_>>()}),
        ))
    }
}
