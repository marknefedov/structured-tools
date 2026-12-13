macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err($crate::Error::from(format!($($arg)+)));
        }
    };
}

mod broker;
mod edits;
mod lsp;
mod mux;
mod registry;
mod shim;
mod symbols;
mod tools;

use lsp::{MAX_FRAME_BYTES, discover_project_root, file_path, is_truly_relative, simplified};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Message(Cow<'static, str>),
    #[error("{0}: {1}")]
    Context(Cow<'static, str>, #[source] Box<Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Int(#[from] std::num::ParseIntError),
    #[error("timed out")]
    Timeout(#[from] tokio::time::error::Elapsed),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn context(self, context: impl Into<Cow<'static, str>>) -> Self {
        Self::Context(context.into(), Box::new(self))
    }
}

impl From<&'static str> for Error {
    fn from(s: &'static str) -> Self {
        Self::Message(Cow::Borrowed(s))
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Self::Message(Cow::Owned(s))
    }
}

fn main() -> ExitCode {
    if let Some(res) = maybe_serve_internal_broker() {
        return match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }
    match shim::maybe_dispatch() {
        Ok(Some(code)) => return code,
        Ok(None) => {}
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    }
    if let Err(err) = run() {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Handle internal cold-broker startup (`STRUCTURED_TOOLS_INTERNAL_BROKER=1` with exact
/// `--broker --root <dir>` args) BEFORE shim dispatch so a Windows copied/hardlinked shim
/// starting the broker never re-enters shim dispatch.
fn maybe_serve_internal_broker() -> Option<Result<()>> {
    if env::var_os(lsp::INTERNAL_BROKER_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let args: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    if args.len() != 3 || args[0] != "--broker" || args[1] != "--root" {
        return None;
    }
    Some(serve_broker_root(PathBuf::from(&args[2])))
}

fn serve_broker_root(root: PathBuf) -> Result<()> {
    let root = root
        .canonicalize()
        .map_err(|e| Error::from(e).context("resolving project root"))?;
    ensure!(root.is_dir(), "project root must be a directory");
    broker::serve(root)
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "shim") {
        let rest: Vec<std::ffi::OsString> = args.skip(1).collect();
        return shim::run_cli(&rest);
    }
    let mut root: Option<PathBuf> = None;
    let mut serve = false;
    let mut lsp_mode = false;
    let mut command = vec![];
    while let Some(arg) = args.next() {
        if arg == "--root" {
            root = Some(args.next().ok_or("--root needs a directory")?.into());
        } else if arg == "lsp" {
            lsp_mode = true;
        } else if lsp_mode && arg == "--" {
            command.extend(args);
            break;
        } else if arg == "--broker" {
            serve = true;
        } else if arg == "--version" || arg == "-V" {
            println!("structured-tools {VERSION}");
            return Ok(());
        } else if arg == "--help" || arg == "-h" {
            println!(
                "structured-tools [--root DIRECTORY]\nRun the MCP server over stdio. Without --root, routes lazily across multiple projects.\nWith --root, pins and sandboxes the session to a single project directory.\n\nstructured-tools lsp [--root DIRECTORY] -- SERVER [ARGS...]\nShare a language server over standard LSP stdio.\n\nstructured-tools shim <dir|status|add|remove|sync> [ARGS...]\nManage PATH shims for transparent LSP multiplexing.\n\nstructured-tools --version, -V\nPrint the version and exit."
            );
            return Ok(());
        } else {
            return Err(format!("unknown argument {arg:?}").into());
        }
    }
    if lsp_mode {
        ensure!(!command.is_empty(), "expected lsp -- SERVER [ARGS...]");
        if !serve {
            return mux::proxy(root, command);
        }
    }
    if serve {
        let root = root.ok_or("--broker requires --root")?;
        return serve_broker_root(root);
    }

    let mode = match root {
        Some(path) => {
            let canon = path
                .canonicalize()
                .map_err(|e| Error::from(e).context("resolving project root"))?;
            ensure!(canon.is_dir(), "project root must be a directory");
            ProjectMode::Pinned(canon)
        }
        None => ProjectMode::Global,
    };
    run_mcp(mode)
}

#[derive(Clone, PartialEq, Eq)]
enum ProjectMode {
    Pinned(PathBuf),
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootsState {
    Unsupported,
    Pending,
    Resolved,
    Failed,
}

struct ProjectEntry {
    client: broker::Client,
    last_used: Instant,
}

struct McpSession {
    mode: ProjectMode,
    cwd: PathBuf,
    home: Option<PathBuf>,
    clients: BTreeMap<PathBuf, ProjectEntry>,
    client_roots: Vec<PathBuf>,
    client_supports_roots: bool,
    roots_state: RootsState,
    pending_roots_id: Option<Value>,
    next_server_req: u64,
    idle_ttl: Option<Duration>,
    max_projects: usize,
}

impl McpSession {
    fn open(mode: ProjectMode) -> Result<Self> {
        let cwd = env::current_dir()?.canonicalize()?;
        let idle_secs = env::var("STRUCTURED_TOOLS_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(600);
        let max_projects = env::var("STRUCTURED_TOOLS_MAX_PROJECTS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(8)
            .max(1);
        let mut clients = BTreeMap::new();
        if let ProjectMode::Pinned(ref root) = mode {
            // Preserve eager broker connection in pinned mode.
            clients.insert(
                root.clone(),
                ProjectEntry {
                    client: broker::Client::open(root.clone())?,
                    last_used: Instant::now(),
                },
            );
        }
        Ok(Self {
            mode,
            cwd,
            home: registry::user_home(),
            clients,
            client_roots: vec![],
            client_supports_roots: false,
            roots_state: RootsState::Unsupported,
            pending_roots_id: None,
            next_server_req: 0,
            idle_ttl: (idle_secs > 0).then(|| Duration::from_secs(idle_secs)),
            max_projects,
        })
    }

    fn evict_idle(&mut self) {
        let Some(ttl) = self.idle_ttl else {
            return;
        };
        if matches!(self.mode, ProjectMode::Pinned(_)) {
            return;
        }
        let now = Instant::now();
        self.clients
            .retain(|_, entry| now.duration_since(entry.last_used) < ttl);
    }

    fn ensure_capacity(&mut self, incoming: &Path) {
        self.evict_idle();
        if self.clients.contains_key(incoming) || self.clients.len() < self.max_projects {
            return;
        }
        if let Some(oldest) = self
            .clients
            .iter()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(k, _)| k.clone())
        {
            self.clients.remove(&oldest);
        }
    }

    fn call_broker(&mut self, root: &PathBuf, params: &Value) -> Result<(Value, bool)> {
        if !self.clients.contains_key(root) {
            self.ensure_capacity(root);
            let client = broker::Client::open(root.clone())?;
            self.clients.insert(
                root.clone(),
                ProjectEntry {
                    client,
                    last_used: Instant::now(),
                },
            );
        }
        let res = {
            let entry = self.clients.get_mut(root).unwrap();
            entry.last_used = Instant::now();
            entry.client.call_or_reconnect(params)
        };
        match res {
            Ok(out) => {
                if let Some(entry) = self.clients.get_mut(root) {
                    entry.last_used = Instant::now();
                }
                Ok(out)
            }
            Err(err) => {
                // Evict broken client immediately so a failed project never stays poisoned.
                self.clients.remove(root);
                Err(err)
            }
        }
    }

    fn needs_client_roots(&self, msg: &Value) -> bool {
        if self.mode != ProjectMode::Global
            || self.roots_state != RootsState::Pending
            || self.pending_roots_id.is_none()
            || msg["method"] != "tools/call"
        {
            return false;
        }
        let args = &msg["params"]["arguments"];
        if args.get("root").is_some() {
            return false;
        }
        if args
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|raw| normalize_path(raw).is_ok_and(|p| p.is_absolute()))
        {
            return false;
        }
        true
    }

    fn handle_response(&mut self, msg: &Value) {
        let Some(pending) = &self.pending_roots_id else {
            return;
        };
        if msg["id"] != *pending {
            return;
        }
        self.pending_roots_id = None;
        if msg.get("error").is_some_and(|e| !e.is_null()) {
            self.client_roots.clear();
            self.roots_state = RootsState::Failed;
            return;
        }
        let Some(roots) = msg
            .get("result")
            .and_then(|r| r.get("roots"))
            .and_then(Value::as_array)
        else {
            self.client_roots.clear();
            self.roots_state = RootsState::Failed;
            return;
        };
        let mut next = vec![];
        for r in roots {
            if let Some(uri) = r["uri"].as_str()
                && let Some(path) = file_path(uri)
                && let Ok(canon) = path.canonicalize()
                && canon.is_dir()
                && !next.contains(&canon)
            {
                next.push(canon);
            }
        }
        self.client_roots = next;
        self.roots_state = RootsState::Resolved;
    }

    fn request_roots(&mut self, out: &mut impl Write, invalidate: bool) -> Result<()> {
        if invalidate {
            self.client_roots.clear();
        }
        if !self.client_supports_roots || self.mode != ProjectMode::Global {
            self.roots_state = RootsState::Unsupported;
            self.pending_roots_id = None;
            return Ok(());
        }
        self.roots_state = RootsState::Pending;
        self.next_server_req += 1;
        let id = json!(format!("st-roots-{}", self.next_server_req));
        self.pending_roots_id = Some(id.clone());
        let req = json!({"jsonrpc":"2.0","id":id,"method":"roots/list","params":{}});
        writeln!(out, "{req}")?;
        out.flush()?;
        Ok(())
    }

    fn ensure_roots_ready(&self) -> Result<()> {
        match self.roots_state {
            RootsState::Unsupported | RootsState::Resolved => Ok(()),
            RootsState::Pending => Err(
                "client workspace roots are still pending (no roots/list reply yet); pass an explicit 'root' or an absolute 'path', or retry"
                    .into(),
            ),
            RootsState::Failed => Err(
                "client roots/list request failed or returned an invalid result; pass an explicit 'root' or an absolute 'path'"
                    .into(),
            ),
        }
    }

    fn resolve_root_arg(&self, raw: &str) -> Result<PathBuf> {
        let p = normalize_path(raw)?;
        let abs = if p.is_absolute() {
            p
        } else if is_truly_relative(&p) {
            simplified(&self.cwd).join(p)
        } else {
            return Err(format!("invalid root path {raw:?}").into());
        };
        let canon = abs.canonicalize().map_err(|e| {
            Error::from(e).context(format!("resolving root {}", simplified(&abs).display()))
        })?;
        ensure!(
            canon.is_dir(),
            "root {} is not a directory",
            simplified(&canon).display()
        );
        Ok(canon)
    }

    fn run_tool(&mut self, params: &Value) -> Result<(Value, bool)> {
        self.evict_idle();
        let name = params["name"].as_str().unwrap_or_default();
        let args_val = &params["arguments"];
        ensure!(
            args_val.is_null() || args_val.is_object(),
            "arguments must be an object"
        );
        let mut forwarded_args = args_val.as_object().cloned().unwrap_or_default();
        let explicit_root = match forwarded_args.remove("root") {
            Some(v) => {
                let s = v
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("root must be a nonempty string")?;
                Some(self.resolve_root_arg(s)?)
            }
            None => None,
        };
        let raw_path = match forwarded_args.get("path") {
            Some(v) => {
                let s = v
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("path must be a nonempty string")?;
                Some(s.to_owned())
            }
            None => None,
        };

        if let ProjectMode::Pinned(pinned) = self.mode.clone() {
            if let Some(ref r) = explicit_root {
                ensure!(
                    r == &pinned,
                    "server is pinned to --root {}, cannot access {}",
                    simplified(&pinned).display(),
                    simplified(r).display()
                );
            }
            if let Some(ref raw_path) = raw_path {
                let p = normalize_path(raw_path)?;
                if p.is_absolute() {
                    let canon = p.canonicalize().map_err(|e| {
                        Error::from(e).context(format!("resolving {}", simplified(&p).display()))
                    })?;
                    ensure!(
                        canon.starts_with(&pinned),
                        "path {} is outside pinned root {}",
                        simplified(&canon).display(),
                        simplified(&pinned).display()
                    );
                    let rel = canon
                        .strip_prefix(&pinned)
                        .map_err(|_| "failed to relativize path")?;
                    forwarded_args.insert("path".into(), json!(rel_to_string(rel)?));
                } else if !is_truly_relative(&p) {
                    return Err(format!(
                        "invalid path {raw_path:?}; pass an absolute or project-relative path"
                    )
                    .into());
                }
            }
            if name == "status" {
                forwarded_args.remove("path");
            }
            let call = json!({"name": name, "arguments": forwarded_args});
            return self.call_broker(&pinned, &call);
        }

        // Global mode
        if name == "status" && explicit_root.is_none() && raw_path.is_none() {
            return Ok((self.global_status(), false));
        }

        let (target_root, rewritten_path) = match raw_path.as_deref() {
            Some(raw) => self.resolve_global_path(raw, explicit_root)?,
            None => (self.resolve_global_dir(explicit_root)?, None),
        };
        if name == "status" {
            forwarded_args.remove("path");
        } else if let Some(rel) = rewritten_path {
            forwarded_args.insert("path".into(), json!(rel));
        }
        let call = json!({"name": name, "arguments": forwarded_args});
        self.call_broker(&target_root, &call)
    }

    fn resolve_global_dir(&self, explicit_root: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(r) = explicit_root {
            return Ok(r);
        }
        self.ensure_roots_ready()?;
        if self.client_roots.len() == 1 {
            return discover_project_root(
                &self.client_roots[0],
                &self.client_roots,
                self.home.as_deref(),
            );
        }
        if self.client_roots.len() > 1 {
            let list: Vec<_> = self
                .client_roots
                .iter()
                .map(|r| simplified(r).display().to_string())
                .collect();
            return Err(format!(
                "multiple workspace roots active ({}); pass 'root' or 'path'",
                list.join(", ")
            )
            .into());
        }
        discover_project_root(&self.cwd, &[], self.home.as_deref())
    }

    fn resolve_existing_path(&self, joined: &Path) -> Result<(PathBuf, String)> {
        let canon = joined.canonicalize().map_err(|e| {
            Error::from(e).context(format!("resolving {}", simplified(joined).display()))
        })?;
        let broker_root = discover_project_root(&canon, &self.client_roots, self.home.as_deref())?;
        let rel = canon.strip_prefix(&broker_root).map_err(|_| {
            format!(
                "resolved path {} is outside project root {}",
                simplified(&canon).display(),
                simplified(&broker_root).display()
            )
        })?;
        Ok((broker_root, rel_to_string(rel)?))
    }

    fn resolve_relative_under(&self, base: &Path, rel: &Path) -> Result<(PathBuf, Option<String>)> {
        let joined = simplified(base).join(rel);
        if joined.exists() {
            let (root, norm_rel) = self.resolve_existing_path(&joined)?;
            return Ok((root, Some(norm_rel)));
        }
        let broker_root = discover_project_root(base, &self.client_roots, self.home.as_deref())?;
        let prefixed = match base.strip_prefix(&broker_root) {
            Ok(prefix) if !prefix.as_os_str().is_empty() => Some(rel_to_string(&prefix.join(rel))?),
            _ => None,
        };
        Ok((broker_root, prefixed))
    }

    fn resolve_global_path(
        &self,
        raw_path: &str,
        explicit_root: Option<PathBuf>,
    ) -> Result<(PathBuf, Option<String>)> {
        let p = normalize_path(raw_path)?;
        if p.is_absolute() {
            let canon = p.canonicalize().map_err(|e| {
                Error::from(e).context(format!("resolving {}", simplified(&p).display()))
            })?;
            let broker_root = match explicit_root {
                Some(r) => {
                    ensure!(
                        canon.starts_with(&r),
                        "path {} is outside root {}",
                        simplified(&canon).display(),
                        simplified(&r).display()
                    );
                    r
                }
                None => discover_project_root(&canon, &self.client_roots, self.home.as_deref())?,
            };
            let rel = canon
                .strip_prefix(&broker_root)
                .map_err(|_| "failed to relativize path")?;
            return Ok((broker_root, Some(rel_to_string(rel)?)));
        }

        ensure!(
            is_truly_relative(&p),
            "invalid path {raw_path:?}; pass an absolute path or a relative path"
        );

        if let Some(r) = explicit_root {
            return Ok((r, None));
        }

        self.ensure_roots_ready()?;

        if self.client_roots.len() == 1 {
            return self.resolve_relative_under(&self.client_roots[0], &p);
        }

        if self.client_roots.len() > 1 {
            let matches: Vec<&PathBuf> = self
                .client_roots
                .iter()
                .filter(|r| simplified(r).join(&p).exists())
                .collect();
            if matches.len() == 1 {
                return self
                    .resolve_existing_path(&simplified(matches[0]).join(&p))
                    .map(|(root, rel)| (root, Some(rel)));
            }
            let roots: Vec<_> = self
                .client_roots
                .iter()
                .map(|r| simplified(r).display().to_string())
                .collect();
            return Err(format!(
                "relative path {raw_path:?} is ambiguous or missing across workspace roots ({}); pass an absolute 'path' or explicit 'root'",
                roots.join(", ")
            )
            .into());
        }

        self.resolve_relative_under(&self.cwd, &p)
    }

    fn global_status(&mut self) -> Value {
        self.evict_idle();
        let roots: Vec<PathBuf> = self.clients.keys().cloned().collect();
        let mut projects = vec![];
        for root in roots {
            let call = json!({"name": "status", "arguments": {"include_available": false}});
            let probe = self.clients.get_mut(&root).map(|entry| {
                let res = entry.client.call_existing(&call);
                let idle_secs = entry.last_used.elapsed().as_secs();
                (res, idle_secs)
            });
            match probe {
                Some((Ok((mut data, false)), idle_secs)) => {
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("idle_secs".into(), json!(idle_secs));
                    }
                    projects.push(data);
                }
                _ => {
                    // Remove dead/disconnected projects instead of failing or respawning.
                    self.clients.remove(&root);
                }
            }
        }
        let client_roots: Vec<_> = self
            .client_roots
            .iter()
            .map(|r| simplified(r).display().to_string())
            .collect();
        json!({
            "mode": "global",
            "shim_pid": std::process::id(),
            "client_roots": client_roots,
            "idle_timeout_secs": self.idle_ttl.map_or(0, |d| d.as_secs()),
            "max_projects": self.max_projects,
            "projects": projects,
        })
    }
}

fn normalize_path(raw: &str) -> Result<PathBuf> {
    ensure!(!raw.is_empty(), "path must not be empty");
    ensure!(
        !raw.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://")),
        "pass a filesystem path rather than a file:// URI"
    );
    Ok(simplified(Path::new(raw)).to_path_buf())
}

fn rel_to_string(rel: &Path) -> Result<String> {
    let s = rel.to_str().ok_or("non-UTF-8 path")?;
    #[cfg(windows)]
    return Ok(s.replace('\\', "/"));
    #[cfg(not(windows))]
    Ok(s.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
enum LineFrame {
    Line(String),
    TooLarge,
    InvalidUtf8,
    Eof,
}

fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<LineFrame> {
    let mut buf = Vec::new();
    let mut too_large = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            if too_large {
                return Ok(LineFrame::TooLarge);
            }
            if buf.is_empty() {
                return Ok(LineFrame::Eof);
            }
            return Ok(match String::from_utf8(buf) {
                Ok(line) => LineFrame::Line(line),
                Err(_) => LineFrame::InvalidUtf8,
            });
        }

        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take_len = newline_pos.map_or(available.len(), |pos| pos + 1);

        if !too_large {
            if buf.len().saturating_add(take_len) > max_bytes {
                too_large = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..take_len]);
            }
        }

        reader.consume(take_len);

        if newline_pos.is_some() {
            if too_large {
                return Ok(LineFrame::TooLarge);
            }
            return Ok(match String::from_utf8(buf) {
                Ok(line) => LineFrame::Line(line),
                Err(_) => LineFrame::InvalidUtf8,
            });
        }
    }
}

fn run_mcp(mode: ProjectMode) -> Result<()> {
    let mut session = McpSession::open(mode)?;
    let (tx, rx) = mpsc::sync_channel::<io::Result<LineFrame>>(64);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            match read_bounded_line(&mut stdin, MAX_FRAME_BYTES) {
                Ok(LineFrame::Eof) => return,
                Ok(frame) => {
                    if tx.send(Ok(frame)).is_err() {
                        return;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err));
                    return;
                }
            }
        }
    });

    let mut out = io::stdout().lock();
    let mut buffered: VecDeque<LineFrame> = VecDeque::new();
    loop {
        let frame = if let Some(frame) = buffered.pop_front() {
            frame
        } else {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(frame)) => frame,
                Ok(Err(err)) => return Err(err.into()),
                Err(RecvTimeoutError::Timeout) => {
                    session.evict_idle();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        };

        let line = match frame {
            LineFrame::Line(line) => line,
            LineFrame::TooLarge => {
                writeln!(
                    out,
                    "{}",
                    error(Value::Null, -32600, "Message exceeds 16 MiB")
                )?;
                out.flush()?;
                continue;
            }
            LineFrame::InvalidUtf8 => {
                writeln!(out, "{}", error(Value::Null, -32700, "Parse error"))?;
                out.flush()?;
                continue;
            }
            LineFrame::Eof => return Ok(()),
        };

        let msg: Value = match serde_json::from_str(&line) {
            Ok(msg) => msg,
            Err(_) => {
                writeln!(out, "{}", error(Value::Null, -32700, "Parse error"))?;
                out.flush()?;
                continue;
            }
        };

        if msg.get("method").is_none() && msg.get("id").is_some() {
            session.handle_response(&msg);
            continue;
        }

        if session.needs_client_roots(&msg) {
            let deadline = Instant::now() + Duration::from_millis(500);
            while session.roots_state == RootsState::Pending
                && session.pending_roots_id.is_some()
                && buffered.len() < 64
            {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                match rx.recv_timeout(rem) {
                    Ok(Ok(LineFrame::Line(next_line))) => {
                        if let Ok(next_msg) = serde_json::from_str::<Value>(&next_line)
                            && next_msg.get("method").is_none()
                            && next_msg.get("id").is_some()
                        {
                            session.handle_response(&next_msg);
                            continue;
                        }
                        buffered.push_back(LineFrame::Line(next_line));
                    }
                    Ok(Ok(other_frame)) => {
                        buffered.push_back(other_frame);
                    }
                    Ok(Err(err)) => return Err(err.into()),
                    Err(_) => break,
                }
            }
        }

        if let Some(reply) = handle(&mut session, msg, &mut out)? {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn handle(session: &mut McpSession, msg: Value, out: &mut impl Write) -> Result<Option<Value>> {
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Ok(Some(error(Value::Null, -32600, "Invalid request")));
    }
    let method = msg["method"].as_str().unwrap_or_default();
    let Some(id) = msg.get("id").cloned() else {
        match method {
            "notifications/initialized" | "initialized" => {
                let _ = session.request_roots(out, false);
            }
            "notifications/roots/list_changed" => {
                let _ = session.request_roots(out, true);
            }
            _ => (),
        }
        return Ok(None);
    };
    let params = &msg["params"];
    let result = match method {
        "initialize" => {
            session.client_supports_roots = params["capabilities"]["roots"].is_object();
            session.client_roots.clear();
            session.pending_roots_id = None;
            session.roots_state =
                if session.client_supports_roots && session.mode == ProjectMode::Global {
                    RootsState::Pending
                } else {
                    RootsState::Unsupported
                };
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or("2025-11-25");
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "structured-tools", "version": VERSION}
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools::list()}),
        "tools/call" => {
            if !tools::known(params["name"].as_str().unwrap_or_default()) {
                return Ok(Some(error(id, -32602, "Unknown tool")));
            }
            let (text, failed) = match session.run_tool(params) {
                Ok((data, is_err)) => {
                    let s = match data {
                        Value::String(s) if is_err => s,
                        other => other.to_string(),
                    };
                    (s, is_err)
                }
                Err(err) => (err.to_string(), true),
            };
            json!({"content":[{"type":"text","text":text}],"isError":failed})
        }
        _ => return Ok(Some(error(id, -32601, "Method not found"))),
    };
    Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufReader, Cursor};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "structured-tools-main-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn global_session(cwd: PathBuf) -> McpSession {
        McpSession {
            mode: ProjectMode::Global,
            cwd,
            home: None,
            clients: BTreeMap::new(),
            client_roots: vec![],
            client_supports_roots: false,
            roots_state: RootsState::Unsupported,
            pending_roots_id: None,
            next_server_req: 0,
            idle_ttl: None,
            max_projects: 8,
        }
    }

    fn init_session(session: &mut McpSession, supports_roots: bool) -> Vec<Value> {
        let mut out = Vec::new();
        let caps = if supports_roots {
            json!({"roots": {"listChanged": true}})
        } else {
            json!({})
        };
        let reply = handle(
            session,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":caps}}),
            &mut out,
        )
        .unwrap();
        assert!(reply.is_some());
        let notif = handle(
            session,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            &mut out,
        )
        .unwrap();
        assert!(notif.is_none());
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn roots_unsupported_falls_back_to_cwd() {
        let tmp = TestDir::new("roots-unsupported");
        let cwd = tmp.0.join("cwd-proj");
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::write(cwd.join("lib.rs"), "fn main() {}").unwrap();
        let cwd = cwd.canonicalize().unwrap();

        let mut session = global_session(cwd.clone());
        let sent = init_session(&mut session, false);
        assert!(sent.is_empty());
        assert_eq!(session.roots_state, RootsState::Unsupported);
        assert!(session.pending_roots_id.is_none());

        let (root, rel) = session.resolve_global_path("lib.rs", None).unwrap();
        assert_eq!(root, cwd);
        assert_eq!(rel.as_deref(), Some("lib.rs"));
        assert_eq!(session.resolve_global_dir(None).unwrap(), cwd);
    }

    #[test]
    fn roots_pending_expired_refuses_relative_and_allows_explicit_bypass() {
        let tmp = TestDir::new("roots-pending");
        let cwd = tmp.0.join("cwd-proj");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(cwd.join("lib.rs"), "fn cwd() {}").unwrap();
        fs::write(repo.join("lib.rs"), "fn repo() {}").unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let repo = repo.canonicalize().unwrap();

        let mut session = global_session(cwd);
        let sent = init_session(&mut session, true);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "roots/list");
        assert_eq!(session.roots_state, RootsState::Pending);
        assert_eq!(session.pending_roots_id, Some(sent[0]["id"].clone()));

        let rel_call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"hover","arguments":{"path":"lib.rs"}}});
        let abs_call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hover","arguments":{"path": repo.join("lib.rs")}}});
        let root_call = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"hover","arguments":{"root": repo, "path":"lib.rs"}}});

        assert!(session.needs_client_roots(&rel_call));
        assert!(!session.needs_client_roots(&abs_call));
        assert!(!session.needs_client_roots(&root_call));

        // Simulate expired wait: roots_state remains Pending, so relative fallback to cwd is refused.
        let path_err = session
            .resolve_global_path("lib.rs", None)
            .unwrap_err()
            .to_string();
        assert!(path_err.contains("root"), "{path_err}");
        assert!(path_err.contains("path"), "{path_err}");
        let dir_err = session.resolve_global_dir(None).unwrap_err().to_string();
        assert!(dir_err.contains("root"), "{dir_err}");

        // Explicit `root` and absolute `path` bypass pending state immediately.
        let (abs_root, abs_rel) = session
            .resolve_global_path(repo.join("lib.rs").to_str().unwrap(), None)
            .unwrap();
        assert_eq!(abs_root, repo);
        assert_eq!(abs_rel.as_deref(), Some("lib.rs"));

        let (exp_root, exp_rel) = session
            .resolve_global_path("lib.rs", Some(repo.clone()))
            .unwrap();
        assert_eq!(exp_root, repo);
        assert_eq!(exp_rel, None);
        assert_eq!(
            session.resolve_global_dir(Some(repo.clone())).unwrap(),
            repo
        );
    }

    #[test]
    fn roots_error_and_invalid_reply_transition_to_failed() {
        let tmp = TestDir::new("roots-failed");
        let cwd = tmp.0.join("cwd-proj");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(cwd.join("lib.rs"), "fn cwd() {}").unwrap();
        fs::write(repo.join("lib.rs"), "fn repo() {}").unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let repo = repo.canonicalize().unwrap();

        for bad_reply in [
            json!({"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"}}),
            json!({"jsonrpc":"2.0","result":{"unexpected":true}}),
        ] {
            let mut session = global_session(cwd.clone());
            let sent = init_session(&mut session, true);
            let mut reply = bad_reply;
            reply["id"] = sent[0]["id"].clone();
            session.handle_response(&reply);

            assert_eq!(session.roots_state, RootsState::Failed);
            assert!(session.pending_roots_id.is_none());

            let rel_call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"hover","arguments":{"path":"lib.rs"}}});
            assert!(!session.needs_client_roots(&rel_call));

            // Relative paths refuse cwd fallback.
            let err = session
                .resolve_global_path("lib.rs", None)
                .unwrap_err()
                .to_string();
            assert!(err.contains("root"), "{err}");
            assert!(err.contains("path"), "{err}");
            assert!(session.resolve_global_dir(None).is_err());

            // Explicit `root` and absolute `path` still succeed.
            let (abs_root, abs_rel) = session
                .resolve_global_path(repo.join("lib.rs").to_str().unwrap(), None)
                .unwrap();
            assert_eq!(abs_root, repo);
            assert_eq!(abs_rel.as_deref(), Some("lib.rs"));
            assert_eq!(
                session.resolve_global_dir(Some(repo.clone())).unwrap(),
                repo
            );
        }
    }

    #[test]
    fn roots_delayed_valid_reply_recovers_to_resolved() {
        let tmp = TestDir::new("roots-delayed");
        let cwd = tmp.0.join("cwd-proj");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(cwd.join("lib.rs"), "fn cwd() {}").unwrap();
        fs::write(repo.join("lib.rs"), "fn repo() {}").unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let repo = repo.canonicalize().unwrap();

        let mut session = global_session(cwd.clone());
        let sent = init_session(&mut session, true);
        let req_id = sent[0]["id"].clone();

        // Initially refused while pending.
        assert!(session.resolve_global_path("lib.rs", None).is_err());

        // Delayed valid roots/list response arrives later.
        session.handle_response(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"roots": [{"uri": crate::lsp::file_uri(&repo).unwrap()}]}
        }));
        assert_eq!(session.roots_state, RootsState::Resolved);
        assert!(session.pending_roots_id.is_none());

        let (resolved_root, rel) = session.resolve_global_path("lib.rs", None).unwrap();
        assert_eq!(resolved_root, repo);
        assert_eq!(rel.as_deref(), Some("lib.rs"));
        assert_eq!(session.resolve_global_dir(None).unwrap(), repo);

        // notifications/roots/list_changed clears roots and returns to Pending until new reply arrives.
        let mut out = Vec::new();
        handle(
            &mut session,
            json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
            &mut out,
        )
        .unwrap();
        assert_eq!(session.roots_state, RootsState::Pending);
        assert!(session.client_roots.is_empty());
        assert!(session.resolve_global_path("lib.rs", None).is_err());

        // Explicitly empty roots/list reply resolves and allows cwd fallback.
        let next_req: Value =
            serde_json::from_str(std::str::from_utf8(&out).unwrap().trim()).unwrap();
        session.handle_response(&json!({
            "jsonrpc": "2.0",
            "id": next_req["id"],
            "result": {"roots": []}
        }));
        assert_eq!(session.roots_state, RootsState::Resolved);
        let (fallback_root, fallback_rel) = session.resolve_global_path("lib.rs", None).unwrap();
        assert_eq!(fallback_root, cwd);
        assert_eq!(fallback_rel.as_deref(), Some("lib.rs"));
    }

    #[test]
    fn read_bounded_line_normal_and_eof_without_newline() {
        let mut reader = BufReader::with_capacity(4, Cursor::new(b"{\"a\":1}\n{\"b\":2}"));
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap(),
            LineFrame::Line("{\"a\":1}\n".into())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap(),
            LineFrame::Line("{\"b\":2}".into())
        );
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), LineFrame::Eof);
    }

    #[test]
    fn read_bounded_line_oversized_drains_and_recovers_next_line() {
        let input = b"12345678\n123456789\n{\"ok\":1}\n";
        let mut reader = BufReader::with_capacity(3, Cursor::new(input));
        // Exact boundary (9 bytes including '\n') succeeds when limit is 9.
        assert_eq!(
            read_bounded_line(&mut reader, 9).unwrap(),
            LineFrame::Line("12345678\n".into())
        );
        // 10 bytes exceeds limit 9 -> TooLarge, drained completely through '\n'.
        assert_eq!(
            read_bounded_line(&mut reader, 9).unwrap(),
            LineFrame::TooLarge
        );
        // Next line is framed cleanly without desync.
        assert_eq!(
            read_bounded_line(&mut reader, 9).unwrap(),
            LineFrame::Line("{\"ok\":1}\n".into())
        );
        assert_eq!(read_bounded_line(&mut reader, 9).unwrap(), LineFrame::Eof);
    }

    #[test]
    fn read_bounded_line_oversized_cuts_multibyte_utf8() {
        // "aaa" (3 bytes) + "🦀" (4 bytes) + "bbb\n" (4 bytes) = 11 bytes.
        // With max_bytes = 5, the limit falls right inside the 4-byte emoji.
        let mut input = Vec::new();
        input.extend_from_slice("aaa🦀bbb\n".as_bytes());
        input.extend_from_slice(b"ok\n");

        let mut reader = BufReader::with_capacity(2, Cursor::new(input));
        assert_eq!(
            read_bounded_line(&mut reader, 5).unwrap(),
            LineFrame::TooLarge
        );
        assert_eq!(
            read_bounded_line(&mut reader, 5).unwrap(),
            LineFrame::Line("ok\n".into())
        );
        assert_eq!(read_bounded_line(&mut reader, 5).unwrap(), LineFrame::Eof);
    }

    #[test]
    fn read_bounded_line_invalid_utf8_recovers_next_line() {
        let input: &[u8] = b"\xff\xfe\n{\"ok\":1}\n\x80\x81";
        let mut reader = BufReader::with_capacity(3, Cursor::new(input));
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap(),
            LineFrame::InvalidUtf8
        );
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap(),
            LineFrame::Line("{\"ok\":1}\n".into())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap(),
            LineFrame::InvalidUtf8
        );
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), LineFrame::Eof);
    }
}
