#![forbid(unsafe_code)]
macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err($crate::Error::from(format!($($arg)+)));
        }
    };
}
mod audit;
mod broker;
mod calls;
mod check;
mod edits;
mod feedback;
mod impact;
mod lsp;
mod mux;
mod peek;
mod query;
mod read;
mod registry;
mod rename;
mod review;
mod shim;
mod symbols;
mod tools;
mod verify;
use lsp::*;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, process::ExitCode};
const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = "structured-tools\nRun the MCP server over stdio using client workspaces or the current directory.\n\nstructured-tools --agent\nStart MCP with on-demand tools and 120 seconds of broker reuse between agents.\n\nstructured-tools peek FILE [NAME... | --match TEXT] [--full]\nRead disk declarations without a language server (Go, Python, Rust, JS, TS).\n\nstructured-tools rename FILE NAME NEW [--apply] [--keep-comments] [--full]\nPreview a semantic rename or apply it explicitly.\n\nstructured-tools verify -- COMMAND [ARG...]\nRun a trusted check and summarize its output and exit status.\n\nstructured-tools read FILE [NAME... | --match TEXT]\nList symbols or print selected bodies from one outline.\n\nstructured-tools impact FILE [NAME...]\nSample uses and tests of unstaged edits or named symbols.\n\nstructured-tools check FILE...\nstructured-tools check FILE --uses NAME...\nShow diagnostics after manual edits, optionally following symbol references. Errors and failed checks exit nonzero.\n\nstructured-tools refs FILE NAME... [--root DIR] [--within DIR] [--exclude-tests] [--coverage] [--source | --usage | --usage-source]\nShow occurrences, source lines or likely calls and other uses.\nRead, check, impact, refs, rename and calls keep servers warm for 60s. Set STRUCTURED_TOOLS_KEEP_WARM_SECS=0 to disable.\n\nstructured-tools calls FILE NAME... [--within DIR] [--exclude-tests] [--summary] [--no-verify]\nFind declarations and direct callers. Output JSON with optional review hints.\n\nstructured-tools lsp -- SERVER [ARGS...]\nShare a language server using the editor workspace or the current directory.\n\nstructured-tools shim <dir|status|add|remove|sync> [ARGS...]\nManage PATH shims for transparent LSP multiplexing.\n\nstructured-tools --version, -V\nPrint the version and exit.";
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);
pub type Result<T> = std::result::Result<T, Error>;
type Target = Result<(PathBuf, Option<String>)>;
impl Error {
    pub fn context(self, ctx: impl std::fmt::Display) -> Self {
        Self(format!("{ctx}: {self}"))
    }
}
macro_rules! from_err {
    (into: $($t:ty),+) => { $(impl From<$t> for Error { fn from(e: $t) -> Self { Self(e.into()) } })+ };
    ($($t:ty),+) => { $(impl From<$t> for Error { fn from(e: $t) -> Self { Self(e.to_string()) } })+ };
    ($t:ty => $m:expr) => { impl From<$t> for Error { fn from(_: $t) -> Self { Self($m.into()) } } };
}
from_err!(into: &str, String);
from_err!(io::Error, serde_json::Error, std::num::ParseIntError);
from_err!(tokio::time::error::Elapsed => "timed out");
pub(crate) fn error(id: Value, code: i64, message: impl AsRef<str>) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message.as_ref()}})
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let internal = env::var_os(INTERNAL_BROKER_ENV).as_deref() == Some(std::ffi::OsStr::new("1"));
    match dispatch(&args, internal) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[std::ffi::OsString], internal: bool) -> Result<ExitCode> {
    if let (true, [f, dir]) = (internal, args)
        && f == "--broker"
    {
        serve_broker(dir)?;
    } else if let Some(code) = shim::maybe_dispatch()? {
        return Ok(code);
    } else if let [cmd, rest @ ..] = args
        && cmd == "verify"
    {
        return verify::cli(rest);
    } else {
        run(args)?;
    }
    Ok(ExitCode::SUCCESS)
}
fn serve_broker(root: &std::ffi::OsStr) -> Result<()> {
    let r = Path::new(root).canonicalize();
    let r = r.map_err(|e| Error::from(e).context("resolving project root"))?;
    ensure!(r.is_dir(), "project root must be a directory");
    broker::serve(r)
}
fn run(args: &[std::ffi::OsString]) -> Result<()> {
    let Some((first, rest)) = args.split_first() else {
        return run_mcp(false);
    };
    match (first.to_str(), rest) {
        (Some("--agent"), []) => return run_mcp(true),
        (Some("peek"), _) => return peek::cli(rest),
        (Some("rename"), _) => return rename::cli(rest),
        (Some("read"), _) => return read::cli(rest),
        (Some("impact"), _) => return impact::cli(rest),
        (Some("check"), _) => return check::cli(rest),
        (Some("calls"), _) => return calls::cli(rest),
        (Some("refs"), _) if query::structured(rest) => return calls::refs_cli(rest),
        (Some("refs"), _) => return query::refs(rest),
        (Some("callers"), _) => return query::callers(rest),
        (Some("def"), _) => return query::def(rest),
        (Some("shim"), _) => return shim::run_cli(rest),
        (Some("lsp"), [d, c @ ..]) if d == "--" && !c.is_empty() => return mux::proxy(c.to_vec()),
        (Some("lsp"), _) => return Err("expected lsp -- SERVER [ARGS...]".into()),
        (Some("--broker"), [dir]) => return serve_broker(dir),
        (Some("--broker"), []) => return Err("missing broker directory".into()),
        (Some("--broker"), _) => return Err("unexpected broker argument".into()),
        (Some("--version" | "-V"), _) => println!("structured-tools {VERSION}"),
        (Some("--help" | "-h"), _) => println!("{HELP}"),
        _ => return Err(format!("unknown argument {first:?}").into()),
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Roots {
    #[default]
    Unsupported,
    Cli,
    Pending(Option<Value>),
    Resolved(Vec<PathBuf>),
    Failed,
}
#[derive(Default)]
struct McpSession {
    cwd: PathBuf,
    home: Option<PathBuf>,
    clients: std::collections::BTreeMap<PathBuf, (broker::Client, Instant)>,
    roots: Roots,
    next_server_req: u64,
    idle_ttl: Option<Duration>,
    max_projects: usize,
    catalog: tools::Catalog,
    keep_warm_secs: u64,
}
impl McpSession {
    fn open(agent: bool) -> Result<Self> {
        Self::open_with_idle(agent, if agent { 120 } else { 0 })
    }
    fn open_with_idle(agent: bool, keep_warm: u64) -> Result<Self> {
        let env_u64 = |k| env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
        let idle = env_u64("STRUCTURED_TOOLS_IDLE_SECS").unwrap_or(600);
        Ok(Self {
            cwd: env::current_dir()?.canonicalize()?,
            home: registry::user_home(),
            catalog: tools::Catalog::new(agent),
            keep_warm_secs: env_u64("STRUCTURED_TOOLS_KEEP_WARM_SECS")
                .unwrap_or(keep_warm)
                .min(broker::MAX_KEEP_WARM),
            idle_ttl: (idle > 0).then(|| Duration::from_secs(idle)),
            max_projects: env_u64("STRUCTURED_TOOLS_MAX_PROJECTS").unwrap_or(8).max(1) as usize,
            ..Default::default()
        })
    }
    fn cli() -> Result<Self> {
        // Unlike a client workspace, cwd is only a fallback when a
        // standalone invocation finds neither Git nor a project config.
        Ok(Self {
            roots: Roots::Cli,
            ..Self::open_with_idle(false, 60)?
        })
    }
    fn roots(&self) -> &[PathBuf] {
        let Roots::Resolved(r) = &self.roots else {
            return &[];
        };
        r
    }
    fn discover(&self, p: &Path) -> Result<PathBuf> {
        let fallback = (self.roots == Roots::Cli).then_some(self.cwd.as_path());
        discover_project_root(p, self.roots(), self.home.as_deref(), fallback)
    }
    fn evict_idle(&mut self) {
        if let Some(ttl) = self.idle_ttl {
            self.clients.retain(|_, (_, t)| t.elapsed() < ttl);
        }
    }
    fn call_broker(&mut self, root: &PathBuf, params: Value) -> Result<(Value, bool)> {
        if !self.clients.contains_key(root) {
            self.evict_idle();
            if self.clients.len() >= self.max_projects {
                let old = self.clients.iter().min_by_key(|e| e.1.1).unwrap().0.clone();
                self.clients.remove(&old);
            }
            let c = broker::Client::open(root.clone())?;
            self.clients.insert(root.clone(), (c, Instant::now()));
        }
        let (client, last) = self.clients.get_mut(root).unwrap();
        *last = Instant::now();
        let mut call = params;
        if self.keep_warm_secs > 0 && call["name"] != "status" {
            call["keep_warm_secs"] = json!(self.keep_warm_secs);
        }
        let res = client.call_or_reconnect(&call);
        if res.is_ok() {
            self.clients.get_mut(root).unwrap().1 = Instant::now();
        } else {
            self.clients.remove(root);
        }
        res
    }
    fn needs_client_roots(&self, msg: &Value) -> bool {
        let args = &msg["params"]["arguments"];
        let has_abs = |s: &str| normalize_path(s).is_ok_and(|p| p.is_absolute());
        matches!(self.roots, Roots::Pending(Some(_)))
            && msg["method"] == "tools/call"
            && msg["params"]["name"] != "load_tool"
            && !args["root"].as_str().is_some_and(|s| !s.is_empty())
            && !args["path"].as_str().is_some_and(has_abs)
    }
    fn handle_response(&mut self, msg: &Value) {
        use Roots::*;
        if !matches!(&self.roots, Pending(Some(id)) if msg["id"] == *id) {
            return;
        }
        let ok = msg["error"].is_null();
        let Some(roots) = ok.then(|| msg["result"]["roots"].as_array()).flatten() else {
            self.roots = Failed;
            return;
        };
        let mut next = vec![];
        let to_c = |r: &Value| file_path(r["uri"].as_str()?)?.canonicalize().ok();
        for c in roots.iter().filter_map(to_c) {
            if c.is_dir() && !next.contains(&c) {
                next.push(c);
            }
        }
        let bad = !roots.is_empty() && next.is_empty();
        self.roots = if bad { Failed } else { Resolved(next) };
    }
    fn run_tool(&mut self, params: &Value) -> Result<(Value, bool, Option<Value>)> {
        self.evict_idle();
        let name = params["name"].as_str().unwrap_or_default();
        let av = &params["arguments"];
        let ok = av.is_null() || av.is_object();
        ensure!(ok, "arguments must be an object");
        let compact = tools::compact_output(name, av)?;
        let verify = match av.get("verify") {
            Some(val) => {
                ensure!(
                    matches!(name, "incoming_calls" | "rename_symbol" | "rename_preview"),
                    "{name} does not support verify"
                );
                val.as_bool().ok_or("expected boolean verify")?
            }
            None => true,
        };
        let mut args = av.as_object().cloned().unwrap_or_default();
        if name != "references" {
            args.remove("format");
        }
        fn nonempty<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{k} must be a nonempty string").into())
        }
        let mut explicit = None;
        if let Some(v) = args.remove("root") {
            let raw = nonempty(&v, "root")?;
            let p = normalize_path(raw)?;
            let valid = p.is_absolute() || is_truly_relative(&p);
            ensure!(valid, "invalid root path {raw:?}");
            let c = canon(&simplified(&self.cwd).join(p), "resolving root")?;
            ensure!(c.is_dir(), "root {} is not a directory", disp(&c));
            explicit = Some(c);
        }
        let raw_path = args.get("path").map(|v| nonempty(v, "path")).transpose()?;
        if name == "status" && explicit.is_none() && raw_path.is_none() {
            return Ok((self.global_status(), false, None));
        }
        let (target_root, rewritten) = self.resolve(raw_path, explicit)?;
        if name == "status" {
            args.remove("path");
        } else if let Some(rel) = rewritten {
            args.insert("path".into(), json!(rel));
        }
        let options = if name == "incoming_calls" {
            Some(calls::Options::parse(&target_root, av, compact)?)
        } else {
            None
        };
        // Keep the broker's reply stable for clients sharing a language server.
        let (mut data, failed) =
            self.call_broker(&target_root, json!({"name": name, "arguments": args}))?;
        let mut review = None;
        if failed {
            return Ok((data, true, None));
        }
        if name == "references" {
            review = take_excluded(&mut data, av);
        }
        if let Some(options) = options {
            let path = Path::new(tools::string(av, "path")?);
            if options.batch {
                review = options.finish(&target_root, path, &mut data, verify)?;
            } else {
                let mut lines = symbols::compact_incoming_calls(&target_root, &data);
                if let Ok(lines) = &mut lines {
                    options.filter(lines);
                    if verify {
                        review =
                            review::calls(&target_root, path, &data[0]["item"], lines, &options);
                    }
                }
                if compact {
                    data = lines?;
                }
            }
        } else if matches!(name, "rename_preview" | "rename_symbol") {
            if let Some(obj) = data.as_object_mut() {
                review = obj.remove("review");
                if compact && let Some(Value::Array(files)) = obj.remove("files") {
                    obj.insert("file_count".into(), json!(files.len()));
                }
            }
        } else if compact {
            if name == "read_symbol" {
                let rows = match &mut data {
                    Value::Array(rows) => rows.as_mut_slice(),
                    row => std::slice::from_mut(row),
                };
                for row in rows {
                    let symbol = row.as_object_mut().ok_or("invalid symbol reply")?;
                    symbol.retain(|key, _| matches!(key.as_str(), "source" | "context" | "error"));
                }
            } else if name == "references" && av["coverage"] == true {
                data["results"] = symbols::compact_locations(&target_root, &data["results"])?;
            } else if matches!(name, "implementations" | "references") {
                data = symbols::compact_locations(&target_root, &data)?;
            } else {
                data = symbols::compact_references(&target_root, &data)?;
            }
        }
        Ok((data, failed, review))
    }
    fn resolve_existing(&self, p: &Path, exp: Option<PathBuf>) -> Target {
        let c = canon(p, "resolving")?;
        let root = exp.map_or_else(|| self.discover(&c), |r| check_inside(&c, &r).map(|()| r))?;
        let (dc, dr) = (disp(&c), disp(&root));
        let rel = simplified(&c).strip_prefix(simplified(&root));
        let rel = rel.map_err(|_| format!("resolved path {dc} is outside project root {dr}"))?;
        Ok((root, Some(rel_str(rel)?)))
    }
    fn resolve(&self, raw: Option<&str>, exp: Option<PathBuf>) -> Target {
        let rel_p = match (raw, exp) {
            (None, Some(r)) => return Ok((r, None)),
            (None, None) => None,
            (Some(raw), exp) => {
                let p = normalize_path(raw)?;
                if p.is_absolute() {
                    return self.resolve_existing(&p, exp);
                }
                let msg = format!("invalid path {raw:?}; pass an absolute path or a relative path");
                ensure!(is_truly_relative(&p), "{msg}");
                if let Some(r) = exp {
                    let j = simplified(&r).join(&p);
                    let chk = j.exists().then(|| canon(&j, "resolving")).transpose()?;
                    check_inside(&chk.unwrap_or_else(|| normalize_abs(&j)), &r)?;
                    return Ok((r, None));
                }
                Some(p)
            }
        };
        let base = match &self.roots {
            Roots::Pending(_) => return Err("client workspace roots are still pending (no roots/list reply yet); pass an explicit 'root' or an absolute 'path', or retry".into()),
            Roots::Failed => return Err("client roots/list request failed or returned an invalid result; pass an explicit 'root' or an absolute 'path'".into()),
            Roots::Resolved(r) if r.len() == 1 => &r[0],
            Roots::Resolved(r) if r.len() > 1 => {
                let rs: Vec<_> = r.iter().map(|x| disp(x).to_string()).collect();
                let rs = rs.join(", ");
                let Some(p) = &rel_p else {
                    return Err(format!("multiple workspace roots active ({rs}); pass 'root' or 'path'").into());
                };
                let has = |x: &&PathBuf| simplified(x).join(p).exists();
                if let [only] = r.iter().filter(has).collect::<Vec<_>>().as_slice() {
                    return self.resolve_existing(&simplified(only).join(p), None);
                }
                let raw = raw.unwrap();
                return Err(format!("relative path {raw:?} is ambiguous or missing across workspace roots ({rs}); pass an absolute 'path' or explicit 'root'").into());
            }
            _ => &self.cwd,
        };
        let Some(p) = rel_p else {
            return Ok((self.discover(base)?, None));
        };
        let joined = simplified(base).join(&p);
        if joined.exists() {
            return self.resolve_existing(&joined, None);
        }
        let root = self.discover(base)?;
        let pre = simplified(base).strip_prefix(simplified(&root)).ok();
        let rel = pre.filter(|pr| !pr.as_os_str().is_empty());
        Ok((root, rel.map(|pr| rel_str(&pr.join(&p))).transpose()?))
    }
    fn global_status(&mut self) -> Value {
        self.evict_idle();
        let mut projects = vec![];
        let call = json!({"name": "status", "arguments": {"include_available": false}});
        self.clients
            .retain(|_, (c, t)| match c.call_existing(&call) {
                Ok((mut d, false)) => {
                    if let Some(o) = d.as_object_mut() {
                        o.insert("idle_secs".into(), json!(t.elapsed().as_secs()));
                    }
                    projects.push(d);
                    true
                }
                Ok((_, true)) => true,
                Err(_) => false,
            });
        let roots: Vec<_> = self.roots().iter().map(|r| disp(r).to_string()).collect();
        json!({"mode": "global", "shim_pid": std::process::id(), "client_roots": roots,
            "idle_timeout_secs": self.idle_ttl.map_or(0, |d| d.as_secs()),
            "max_projects": self.max_projects, "projects": projects})
    }
}
// Say when a filter removed every reference instead of returning a bare {}.
fn take_excluded(data: &mut Value, args: &Value) -> Option<Value> {
    let results = if args["coverage"] == true {
        &mut data["results"]
    } else {
        data
    };
    let mut found = json!({});
    let mut take = |name: &str, row: &mut Value| {
        if let Some(count) = row
            .as_object_mut()
            .and_then(|o| o.remove(symbols::EXCLUDED))
        {
            found[name] = count;
        }
    };
    if args.get("names").is_some() {
        for (name, row) in results.as_object_mut()? {
            take(name, row);
        }
    } else {
        take(args["name"].as_str().unwrap_or("symbol"), results);
    }
    (!found.as_object()?.is_empty()).then(|| json!({"excluded":found}))
}
fn check_inside(p: &Path, r: &Path) -> Result<()> {
    let (ok, dp, dr) = (path_starts_with(p, r), disp(p), disp(r));
    ensure!(ok, "path {dp} is outside project root {dr}");
    Ok(())
}
fn normalize_path(raw: &str) -> Result<PathBuf> {
    ensure!(!raw.is_empty(), "path must not be empty");
    let uri = raw.get(..7).unwrap_or("").eq_ignore_ascii_case("file://");
    ensure!(!uri, "pass a filesystem path rather than a file:// URI");
    Ok(simplified(Path::new(raw)).to_path_buf())
}
fn rel_str(rel: &Path) -> Result<String> {
    let s = rel.to_str().ok_or("non-UTF-8 path")?;
    Ok(cfg!(windows)
        .then(|| s.replace('\\', "/"))
        .unwrap_or_else(|| s.to_owned()))
}
fn write_json(out: &mut impl Write, val: &Value) -> io::Result<()> {
    writeln!(out, "{val}")?;
    out.flush()
}
#[derive(Debug, PartialEq, Eq)]
enum LineFrame {
    Line(String),
    TooLarge,
    InvalidUtf8,
    Eof,
}
fn read_bounded_line(reader: &mut impl BufRead, max: usize) -> io::Result<LineFrame> {
    let (mut buf, mut big) = (Vec::new(), false);
    loop {
        let avail = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let (eof, nl) = (avail.is_empty(), avail.iter().position(|&b| b == b'\n'));
        let take = nl.map_or(avail.len(), |pos| pos + 1);
        if !big && buf.len().saturating_add(take) > max {
            (big, buf) = (true, Vec::new());
        } else if !big {
            buf.extend_from_slice(&avail[..take]);
        }
        reader.consume(take);
        if eof || nl.is_some() {
            return Ok(match (big, eof && buf.is_empty()) {
                (true, _) => LineFrame::TooLarge,
                (_, true) => LineFrame::Eof,
                _ => String::from_utf8(buf).map_or(LineFrame::InvalidUtf8, LineFrame::Line),
            });
        }
    }
}
fn run_mcp(agent: bool) -> Result<()> {
    let mut session = McpSession::open(agent)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<LineFrame>>(64);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let r = read_bounded_line(&mut stdin, MAX_FRAME_BYTES);
            let done = matches!(r, Ok(LineFrame::Eof) | Err(_));
            if matches!(r, Ok(LineFrame::Eof)) || tx.send(r).is_err() || done {
                break;
            }
        }
    });
    let (mut out, mut buffered) = (io::stdout().lock(), std::collections::VecDeque::new());
    let is_resp = |m: &Value| m.get("method").is_none() && m.get("id").is_some();
    loop {
        let frame = match buffered.pop_front() {
            Some(f) => f,
            None => match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(f) => f?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    session.evict_idle();
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            },
        };
        let msg: Value = match match frame {
            LineFrame::Eof => return Ok(()),
            LineFrame::TooLarge => Err((-32600, "Message exceeds 16 MiB")),
            LineFrame::InvalidUtf8 => Err((-32700, "Parse error")),
            LineFrame::Line(l) => serde_json::from_str(&l).map_err(|_| (-32700, "Parse error")),
        } {
            Ok(m) => m,
            Err((c, m)) => {
                write_json(&mut out, &error(Value::Null, c, m))?;
                continue;
            }
        };
        if is_resp(&msg) {
            session.handle_response(&msg);
            continue;
        }
        if session.needs_client_roots(&msg) {
            let dl = Instant::now() + Duration::from_millis(500);
            while matches!(session.roots, Roots::Pending(Some(_))) && buffered.len() < 64 {
                let Some(rem) = dl.checked_duration_since(Instant::now()) else {
                    break;
                };
                let Ok(r) = rx.recv_timeout(rem) else { break };
                match r? {
                    LineFrame::Line(s) => match serde_json::from_str::<Value>(&s) {
                        Ok(m) if is_resp(&m) => session.handle_response(&m),
                        _ => buffered.push_back(LineFrame::Line(s)),
                    },
                    other => buffered.push_back(other),
                }
            }
        }
        if let Some(reply) = handle(&mut session, msg, &mut out)? {
            write_json(&mut out, &reply)?;
        }
    }
}
fn handle(session: &mut McpSession, msg: Value, out: &mut impl Write) -> Result<Option<Value>> {
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Ok(Some(error(Value::Null, -32600, "Invalid request")));
    }
    let method = msg["method"].as_str().unwrap_or_default();
    let Some(id) = msg.get("id").cloned() else {
        let m = method.strip_prefix("notifications/").unwrap_or(method);
        if (m == "initialized" || method == "notifications/roots/list_changed")
            && session.roots != Roots::Unsupported
        {
            session.next_server_req += 1;
            let id = json!(format!("st-roots-{}", session.next_server_req));
            session.roots = Roots::Pending(Some(id.clone()));
            let req = json!({"jsonrpc":"2.0","id":id,"method":"roots/list","params":{}});
            write_json(out, &req)?;
        }
        return Ok(None);
    };
    let params = &msg["params"];
    let result = match method {
        "initialize" => {
            use Roots::*;
            let ok = params["capabilities"]["roots"].is_object();
            session.roots = if ok { Pending(None) } else { Unsupported };
            let v = params["protocolVersion"].as_str().unwrap_or_default();
            let vs = ["2024-11-05", "2025-03-26", "2025-06-18"];
            let ver = if vs.contains(&v) { v } else { "2025-11-25" };
            let caps = if session.catalog.dynamic() {
                json!({"listChanged":true})
            } else {
                json!({})
            };
            json!({"protocolVersion": ver, "capabilities": {"tools": caps}, "serverInfo": {"name": "structured-tools", "version": VERSION},
                "instructions": if session.catalog.dynamic() {
                    format!("{} Use load_tool for additional operations.",calls::GUIDE)
                } else { calls::GUIDE.to_owned() }})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": session.catalog.list()}),
        "tools/call" if session.catalog.dynamic() && params["name"] == "load_tool" => {
            let args = &params["arguments"];
            match session.catalog.load(args) {
                Ok(changed) => {
                    if changed {
                        write_json(
                            out,
                            &json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}),
                        )?;
                    }
                    let data = json!({"available":args["tool"]});
                    json!({"content":[{"type":"text","text":data.to_string()}],"isError":false})
                }
                Err(e) => json!({"content":[{"type":"text","text":e.to_string()}],"isError":true}),
            }
        }
        "tools/call" => {
            if !session
                .catalog
                .visible(params["name"].as_str().unwrap_or_default())
            {
                return Ok(Some(error(id, -32602, "Unknown tool")));
            }
            let (text, failed, review) = match session.run_tool(params) {
                Ok((Value::String(s), true, _)) => (s, true, None),
                Ok((d, e, review)) => (d.to_string(), e, review),
                Err(e) => (e.to_string(), true, None),
            };
            let mut content = vec![json!({"type":"text","text":text})];
            if let Some(review) = review {
                let info = json!({"review":review});
                content.push(json!({"type":"text","text":info.to_string()}));
            }
            json!({"content":content,"isError":failed})
        }
        _ => return Ok(Some(error(id, -32601, "Method not found"))),
    };
    Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mk_session(cwd: PathBuf, roots: bool) -> (McpSession, Vec<Value>) {
        let mut s = McpSession {
            cwd,
            ..Default::default()
        };
        let mut out = Vec::new();
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities": if roots { json!({"roots":{"listChanged":true}}) } else { json!({}) }}});
        let notif = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(handle(&mut s, init, &mut out).unwrap().is_some());
        assert!(handle(&mut s, notif, &mut out).unwrap().is_none());
        let txt = String::from_utf8(out).unwrap();
        let p = |l: &str| serde_json::from_str(l).unwrap();
        (s, txt.lines().map(p).collect())
    }
    #[test]
    fn cli_uses_cwd_only_after_project_markers() {
        let temp = env::temp_dir().join(format!("st-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(temp.join("sub/src")).unwrap();
        let base = temp.canonicalize().unwrap();
        let cwd = base.join("sub");
        let file = cwd.join("src/lib.rs");
        std::fs::write(&file, "").unwrap();
        let session = McpSession {
            cwd: cwd.clone(),
            roots: Roots::Cli,
            ..Default::default()
        };
        assert_eq!(session.discover(&file).unwrap(), cwd);
        std::fs::write(base.join(".structured-tools.json"), "{}").unwrap();
        assert_eq!(session.resolve(Some("src/lib.rs"), None).unwrap().0, base);
        let client = McpSession {
            roots: Roots::Resolved(vec![cwd.clone()]),
            ..session
        };
        assert_eq!(client.discover(&file).unwrap(), cwd);
        std::fs::create_dir(cwd.join("src/.git")).unwrap();
        assert_eq!(client.discover(&file).unwrap(), cwd.join("src"));
        std::fs::remove_dir_all(temp).unwrap();
    }
    #[test]
    fn roots_lifecycle_and_path_containment() {
        let base = env::temp_dir().join(format!("st-main-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (cwd, repo) = (base.join("cwd"), base.join("repo"));
        for d in [&cwd, &repo] {
            std::fs::create_dir_all(d.join(".git")).unwrap();
            std::fs::write(d.join("lib.rs"), "fn f() {}").unwrap();
        }
        let (cwd, repo) = (cwd.canonicalize().unwrap(), repo.canonicalize().unwrap());
        let res = |s: &McpSession, p, r| s.resolve(p, r);
        let (s0, sent0) = mk_session(cwd.clone(), false);
        assert!(sent0.is_empty() && s0.roots == Roots::Unsupported);
        assert_eq!(res(&s0, Some("lib.rs"), None).unwrap().0, cwd);
        let (mut s, sent) = mk_session(cwd.clone(), true);
        assert_eq!(s.roots, Roots::Pending(Some(sent[0]["id"].clone())));
        let call = |a: Value| json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"hover","arguments":a}});
        let cases = json!([[{"path":"lib.rs"}, true], [{"root":null,"path":"lib.rs"}, true], [{"root":"","path":"lib.rs"}, true], [{"path":repo.join("lib.rs")}, false], [{"root":repo,"path":"lib.rs"}, false]]);
        for row in cases.as_array().unwrap() {
            assert_eq!(s.needs_client_roots(&call(row[0].clone())), row[1] == true);
        }
        assert!(res(&s, Some("lib.rs"), None).is_err() && res(&s, None, None).is_err());
        let r = || Some(repo.clone());
        assert_eq!(res(&s, Some("lib.rs"), r()).unwrap(), (repo.clone(), None));
        assert!(res(&s, Some("../cwd/lib.rs"), r()).is_err());
        assert!(res(&s, Some("../missing.rs"), r()).is_err());
        let bads = json!([{"jsonrpc":"2.0","error":{"code":-32601,"message":"no"}}, {"jsonrpc":"2.0","result":{"unexpected":true}}, {"jsonrpc":"2.0","result":{"roots":[{"uri":"https://x/a"}]}}]);
        for mut b in bads.as_array().unwrap().clone() {
            let (mut s2, sent2) = mk_session(cwd.clone(), true);
            b["id"] = sent2[0]["id"].clone();
            s2.handle_response(&b);
            assert!(s2.roots == Roots::Failed && res(&s2, Some("lib.rs"), None).is_err());
        }
        let resp = |id: &Value, r: Value| json!({"jsonrpc":"2.0","id":id,"result":{"roots":r}});
        let u = file_uri(&repo).unwrap();
        s.handle_response(&resp(&sent[0]["id"], json!([{"uri": u}])));
        assert_eq!(res(&s, Some("lib.rs"), None).unwrap().0, repo);
        let mut out = Vec::new();
        let chg = json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"});
        handle(&mut s, chg, &mut out).unwrap();
        let next: Value = serde_json::from_slice(&out).unwrap();
        s.handle_response(&resp(&next["id"], json!([])));
        assert_eq!(res(&s, Some("lib.rs"), None).unwrap().0, cwd);
        let _ = std::fs::remove_dir_all(&base);
    }
    #[test]
    fn read_bounded_line_cases() {
        use LineFrame::*;
        let l = |s: &str| Line(s.into());
        let f = |b: &[u8], cap, max| {
            let mut r = io::BufReader::with_capacity(cap, io::Cursor::new(b));
            let mut out = vec![];
            while let Ok(x @ (Line(_) | TooLarge | InvalidUtf8)) = read_bounded_line(&mut r, max) {
                out.push(x);
            }
            out
        };
        let (a, b) = (b"{\"a\":1}\n{\"b\":2}", b"12345678\n123456789\nok\n");
        let c = b"\xff\xfe\nok\n\x80\x81";
        assert_eq!(f(a, 4, 16), [l("{\"a\":1}\n"), l("{\"b\":2}")]);
        assert_eq!(f(b, 3, 9), [l("12345678\n"), TooLarge, l("ok\n")]);
        assert_eq!(f("aaa🦀bbb\nok\n".as_bytes(), 2, 5), [TooLarge, l("ok\n")]);
        assert_eq!(f(c, 3, 16), [InvalidUtf8, l("ok\n"), InvalidUtf8]);
    }
}
