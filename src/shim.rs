use crate::lsp::{
    INTERNAL_BROKER_ENV, SHIM_DEPTH_ENV, UPSTREAM_ENV, disp, path_starts_with, same_dir_path,
    sanitize_child_path,
};
use crate::registry::{
    DiscoveryOutcome::*, Env, Registry, ServerSpec, exe_stem, is_forbidden_shim_target,
    mise_shims_dirs, normalize_abs, resolve_in_dir, user_home,
};
use crate::{Error, Result, VERSION, mux};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind::{PermissionDenied, WouldBlock};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};
use std::{collections::BTreeMap, env, thread};

const MANIFEST: &str = ".structured-tools-shims.json";

fn env_dir(var: &str) -> Option<PathBuf> {
    env::var_os(var).filter(|s| !s.is_empty()).map(Into::into)
}

pub fn shim_dir() -> Result<Option<PathBuf>> {
    let var = "STRUCTURED_TOOLS_SHIM_DIR";
    if let Some(dir) = env_dir(var) {
        ensure!(dir.is_absolute(), "{var} must be absolute");
        return normalize_abs(&dir).map(Some);
    }
    #[cfg(windows)]
    let data = "LOCALAPPDATA";
    #[cfg(unix)]
    let data = "XDG_DATA_HOME";
    env_dir(data)
        .filter(|d| d.is_absolute())
        .or_else(|| Some(user_home()?.join(".local/share")))
        .map(|base| normalize_abs(&base.join("structured-tools/shims")))
        .transpose()
}

fn shim_name(raw: &str) -> Result<&str> {
    let len = raw.len();
    ensure!((1..=128).contains(&len), "shim name must be 1..=128 bytes");
    let lower = raw.to_ascii_lowercase();
    let name = match lower.strip_suffix(".exe") {
        Some(s) if cfg!(windows) && !s.is_empty() => &raw[..s.len()],
        _ => raw,
    };
    let base = lower.split('.').next().unwrap();
    let devices = "con prn aux nul com1 com2 com3 com4 com5 com6 com7 com8 com9 lpt1 lpt2 lpt3 lpt4 lpt5 lpt6 lpt7 lpt8 lpt9";
    let generic = "bash bun cargo cmd deno dotnet go java mise node npx perl php powershell pwsh python python3 ruby sh structured-tools uv uvx";
    let stem = &lower[..name.len()];
    let reason = match name {
        _ if raw.chars().any(char::is_control) => "contains control characters",
        _ if raw.contains(['/', '\\', ':']) => "must be a single filename",
        _ if name.starts_with(' ') || name.ends_with([' ', '.']) => "is invalid",
        _ if devices.split_whitespace().any(|d| d == base) => "uses a reserved Windows device name",
        _ if generic.split_whitespace().any(|s| s == stem) => {
            "is a generic runtime/tool; refusing to create a shim"
        }
        _ => return Ok(name),
    };
    Err(format!("shim name {raw:?} {reason}").into())
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Origin {
    Sync,
    Manual,
}
use Origin::{Manual, Sync};
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Symlink,
    Hardlink,
    Copy,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    server: String,
    origin: Origin,
    kind: Kind,
    source_exe: String,
    source_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u64,
    shims: BTreeMap<String, Entry>,
}

fn key(name: &str) -> String {
    #[cfg(windows)]
    return name.to_ascii_lowercase();
    #[cfg(unix)]
    name.to_owned()
}

impl Manifest {
    fn lookup(&self, name: &str) -> Option<(&String, &Entry)> {
        let same = |k: &str| k == name || cfg!(windows) && k.eq_ignore_ascii_case(name);
        self.shims.iter().find(|(k, _)| same(k))
    }

    fn read(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(MANIFEST);
        let file = path.display();
        let Some(text) = optional(retry(None, || fs::read_to_string(&path)))
            .map_err(|e| format!("reading {file}: {e}"))?
        else {
            return Ok(None);
        };
        #[derive(Deserialize)]
        struct Header {
            version: u64,
        }
        let parse = |e| format!("parsing {file}: {e}");
        let Header { version } = serde_json::from_str(&text).map_err(parse)?;
        ensure!(
            version == 1,
            "{file}: unsupported manifest version {version} (expected 1); upgrade structured-tools or recreate shims"
        );
        let mut data: Self = serde_json::from_str(&text).map_err(parse)?;
        let mut seen = BTreeMap::new();
        for (name, entry) in &mut data.shims {
            let invalid = |msg: &str| format!("{file}: invalid shim entry {name:?}: {msg}");
            let norm = shim_name(name).map_err(|e| invalid(&e.to_string()))?;
            ensure!(name == norm, "{}", invalid("name is not canonical"));
            if let Some(prev) = seen.insert(key(name), name) {
                return Err(invalid(&format!("case-colliding shim entries with {prev:?}")).into());
            }
            let fields = [&entry.server, &entry.source_exe, &entry.source_version];
            let complete = fields.iter().all(|v| !v.is_empty());
            ensure!(complete, "{}", invalid("missing string field"));
            if let Some(hex) = &mut entry.sha256 {
                let valid = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
                ensure!(valid, "{}", invalid("invalid sha256 digest"));
                hex.make_ascii_lowercase();
            }
        }
        Ok(Some(data))
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let bytes = serde_json::to_string_pretty(self)? + "\n";
        atomic(&dir.join(MANIFEST), |tmp| {
            write_new(tmp, |f| {
                f.write_all(bytes.as_bytes())?;
                f.sync_all()
            })
        })
    }
}

fn write_new(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
    let mut file = File::create_new(path).map_err(|e| format!("creating {}: {e}", disp(path)))?;
    if let Err(e) = write(&mut file) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!("writing {}: {e}", disp(path)).into());
    }
    Ok(())
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

// Lock open and acquisition share one deadline. Readers and renames get five short attempts.
fn retry<T>(deadline: Option<Instant>, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let delay = Duration::from_millis(deadline.map_or(15, |_| 25));
    let mut retries = 0;
    loop {
        let result = op();
        let Err(e) = &result else { return result };
        let retry = matches!(e.kind(), PermissionDenied | WouldBlock)
            || matches!(e.raw_os_error(), Some(32 | 33));
        if !retry || deadline.map_or(retries >= 4, |end| Instant::now() >= end) {
            return result;
        }
        retries += 1;
        thread::sleep(delay);
    }
}

fn lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", disp(dir)))?;
    let path = dir.join(".structured-tools-shims.lock");
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(false);
    #[cfg(windows)]
    opts.share_mode(7);
    let dir = disp(dir);
    let deadline = Some(Instant::now() + Duration::from_secs(5));
    let file = retry(deadline, || opts.open(&path))
        .map_err(|e| format!("opening {}: {e}", disp(&path)))?;
    retry(deadline, || file.try_lock().map_err(Into::into)).map_err(|_| {
        format!("shim directory {dir} is locked by another structured-tools process; retry shortly")
    })?;
    Ok(file)
}

fn atomic<T>(dest: &Path, stage: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let id = getrandom::u64().map_err(|e| e.to_string())?;
    let tmp = dest.with_file_name(format!(".structured-tools-stage-{id:x}.tmp"));
    let staged = stage(&tmp)?;
    if let Err(e) = retry(None, || fs::rename(&tmp, dest)) {
        let _ = fs::remove_file(tmp);
        let path = disp(dest);
        let hint = "close editors or running shims holding this executable and retry";
        return Err(format!("replacing {path}: {e} ({hint})").into());
    }
    Ok(staged)
}

#[cfg(windows)]
fn sha256(mut reader: impl io::Read) -> Result<String> {
    use sha2::{Digest, Sha256};
    let (mut hash, mut buf) = (Sha256::new(), [0; 65536]);
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn global(arg: &str) -> bool {
    let flags = "-h --help -V --version --show-eula --reset-eula --print-config-schema --client --node-ipc --ipc --stdio=false";
    let options = "--check --socket --unix-socket --port -listen --listen -remote --remote --pipe";
    let key = arg.split('=').next().unwrap();
    flags.split_whitespace().any(|f| f == arg) || options.split_whitespace().any(|f| f == key)
}

fn transport(s: &str) -> bool {
    matches!(s, "--stdio" | "--languageserver" | "--lsp" | "--server")
}

// Configured subcommands accept only known selectors. User arguments may also contain
// unrelated flags, but any explicit method or protocol must agree with the configuration.
fn selectors<'a>(
    mut args: impl Iterator<Item = Option<&'a str>>,
    strict: bool,
) -> Option<Vec<(&'a str, Option<&'a str>)>> {
    let mut result = Vec::new();
    while let Some(arg) = args.next() {
        let Some(s) = arg else { continue };
        let (flag, value) = s.split_once('=').map_or((s, None), |(f, v)| (f, Some(v)));
        if matches!(flag, "-m" | "--method" | "--protocol") {
            if strict && value == Some("") {
                return None;
            }
            let value = value.or_else(|| args.next().flatten())?;
            result.push((flag, Some(value)));
        } else if transport(s) {
            result.push((s, None));
        } else if strict {
            return None;
        }
    }
    Some(result)
}

fn multiplex(name: &str, cmd: &[String], args: &[OsString], tty: bool, pass: &OsStr) -> bool {
    let expected = cmd.get(1..).unwrap_or_default();
    let pass = pass.to_string_lossy();
    let value = pass.trim().to_ascii_lowercase();
    let forced = !matches!(value.as_str(), "" | "0" | "false" | "no");
    if tty || forced || args.first().is_some_and(|a| a == "--") {
        return false;
    }
    let args = args.split(|a| a == "--").next().unwrap();
    if args.iter().any(|a| a.to_str().is_some_and(global)) {
        return false;
    }
    let first = args.first().and_then(|a| a.to_str());
    let flag = first.is_some_and(|s| s.starts_with('-'));
    if expected.is_empty() {
        let serve = name.eq_ignore_ascii_case("gopls") && first == Some("serve");
        return args.is_empty() || flag || serve;
    }
    let matches = |n: usize| args.iter().take(n).eq(expected[..n].iter().map(OsStr::new));
    let exact = || args.len() == expected.len() && matches(args.len());
    let n = expected.iter().take_while(|s| !s.starts_with('-')).count();
    let required = if n == 0 {
        let mut flags = expected.iter().filter(|s| transport(s));
        let (Some(f), None) = (flags.next(), flags.next()) else {
            return exact();
        };
        if !flag {
            return false;
        }
        vec![(f.as_str(), None)]
    } else {
        if !matches(n) {
            return false;
        }
        let Some(list) = selectors(expected[n..].iter().map(|s| Some(s.as_str())), true) else {
            return exact();
        };
        list
    };
    selectors(args[n..].iter().map(|a| a.to_str()), false).is_some_and(|actual| {
        required.iter().all(|s| actual.contains(s))
            && actual.iter().all(|s| s.1.is_none() || required.contains(s))
    })
}

fn eligible<'a>(server: &str, command: &'a [String]) -> Option<&'a str> {
    let name = shim_name(command.first()?).ok()?;
    let lower = name.to_ascii_lowercase();
    let dedicated = "bash-language-server graphql-lsp marksman postgres-language-server sql-language-server terraform-ls";
    let lsp = matches!(
        lower.as_str(),
        "haskell-language-server-wrapper" | "mesonlsp"
    );
    let ok = match &command[1..] {
        [] => true,
        [arg] if arg == "--stdio" || arg == "--languageserver" => true,
        [arg] if arg == "--lsp" => lsp,
        _ => dedicated.split_whitespace().any(|s| s == server),
    };
    (ok && lower != "solc").then_some(name)
}

fn paths() -> Vec<PathBuf> {
    let path = env::var_os("PATH");
    let cwd = env::current_dir().unwrap_or_default();
    let entries = path.iter().flat_map(env::split_paths);
    entries.map(|p| cwd.join(p)).collect()
}

fn invoked(arg: &Path, dir: &Path) -> bool {
    let inside = |p: &Path| p.parent().is_some_and(|d| same_dir_path(d, dir));
    #[cfg(windows)]
    if env::current_exe().is_ok_and(|exe| inside(&exe)) {
        return true;
    }
    if arg.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
        return inside(arg);
    }
    #[cfg(windows)]
    return false;
    #[cfg(unix)]
    paths()
        .iter()
        .find_map(|p| resolve_in_dir(p, arg.to_str()?))
        .is_some_and(|p| inside(&p))
}

pub fn maybe_dispatch() -> Result<Option<ExitCode>> {
    let mut argv = env::args_os();
    let arg = PathBuf::from(argv.next().unwrap_or_default());
    let Some(name) = exe_stem(&arg).filter(|s| !s.eq_ignore_ascii_case("structured-tools")) else {
        return Ok(None);
    };
    let Some(dir) = shim_dir()?.filter(|d| invoked(&arg, d)) else {
        return Ok(None);
    };
    ensure!(
        env::var_os(UPSTREAM_ENV).as_deref() != Some(OsStr::new("1")),
        "refusing recursive structured-tools shim dispatch for {name:?}: an upstream language server or wrapper re-invoked the shim inside {}",
        disp(&dir)
    );
    let raw = env::var(SHIM_DEPTH_ENV).unwrap_or_default();
    let depth = raw.parse::<u32>().unwrap_or_default();
    ensure!(
        depth < 2,
        "refusing recursive structured-tools shim passthrough for {name:?}: shim depth limit (2) exceeded"
    );
    let path = dir.join(MANIFEST);
    let data = Manifest::read(&dir)?.ok_or_else(|| format!("shim {name:?} was invoked from {}, but manifest {} is missing; run `structured-tools shim sync` to rebuild shims", disp(&dir), disp(&path)))?;
    let (launcher, entry) = data.lookup(name).ok_or_else(|| format!("executable {name:?} in {} is not registered in {}; run `structured-tools shim status` or `structured-tools shim add {name}`", disp(&dir), disp(&path)))?;
    let args: Vec<_> = argv.collect();
    let reg = Registry::load_user_only(Env::system())?;
    let pass = env::var_os("STRUCTURED_TOOLS_PASSTHROUGH").unwrap_or_default();
    let tty = io::stdin().is_terminal();
    if let Some(s) = reg.server_spec(&entry.server).filter(|s| s.enabled)
        && multiplex(&s.name, &s.command, &args, tty, &pass)
    {
        mux::proxy_shim(entry.server.clone(), launcher.clone(), args)?;
        return Ok(Some(ExitCode::SUCCESS));
    }
    let target = reg
        .resolve_passthrough_executable(Some(&entry.server), launcher)
        .map_err(|e| e.context(format!("cannot find real executable for shim {launcher:?}")))?;
    let mut cmd = Command::new(&target);
    cmd.args(args)
        .env_remove(INTERNAL_BROKER_ENV)
        .env(SHIM_DEPTH_ENV, (depth + 1).to_string());
    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    cmd.env_remove("PATH");
    if let Some(clean) = sanitize_child_path(env::var_os("PATH").as_deref(), Some(&dir), &cwd) {
        cmd.env("PATH", clean);
    }
    let failure = |e| Error::from(e).context(format!("executing {}", disp(&target)));
    #[cfg(unix)]
    return Err(failure(std::os::unix::process::CommandExt::exec(&mut cmd)));
    #[cfg(windows)]
    std::process::exit(cmd.status().map_err(failure)?.code().unwrap_or(1))
}

enum State {
    Missing,
    Current,
    Stale,
    Conflict(String),
}
use State::*;

struct Store {
    dir: PathBuf,
    exe: PathBuf,
    hash: Option<String>,
}

impl Store {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}{}", env::consts::EXE_SUFFIX))
    }

    fn state(&self, name: &str, old: Option<&Entry>) -> Result<State> {
        let path = self.path(name);
        let file = disp(&path);
        let conflict = |reason: &str| Ok(Conflict(format!("{file} {reason}")));
        let Some(meta) =
            optional(fs::symlink_metadata(&path)).map_err(|e| format!("inspecting {file}: {e}"))?
        else {
            return Ok(Missing);
        };
        let Some(e) = old else {
            return Ok(Conflict(format!("unmanaged file already exists at {file}")));
        };
        #[cfg(unix)]
        let current = {
            if !meta.is_symlink() {
                return conflict("is not a symlink (expected managed shim)");
            }
            let link = fs::read_link(&path)?;
            let target = self.dir.join(&link);
            let current = same_dir_path(&target, &self.exe);
            if !current && !same_dir_path(&target, Path::new(&e.source_exe)) {
                return conflict(&format!("points to {}, not structured-tools", disp(&link)));
            }
            current
        };
        #[cfg(windows)]
        let current = {
            if !meta.is_file() {
                return conflict("is not a regular file (directory, symlink, or reparse point)");
            }
            let digest = Some(sha256(File::open(&path)?)?);
            if digest != self.hash && digest != e.sha256 {
                return conflict(
                    "digest does not match recorded shim or current structured-tools binary",
                );
            }
            digest == self.hash && e.sha256 == self.hash
        };
        let fresh =
            current && e.source_version == VERSION && e.source_exe == disp(&self.exe).to_string();
        Ok(if fresh { Current } else { Stale })
    }
    #[cfg(unix)]
    fn create(&self, dest: &Path) -> Result<Kind> {
        std::os::unix::fs::symlink(&self.exe, dest)
            .map_err(|e| format!("creating shim symlink {}: {e}", disp(dest)))?;
        Ok(Kind::Symlink)
    }
    #[cfg(windows)]
    fn create(&self, dest: &Path) -> Result<Kind> {
        if fs::hard_link(&self.exe, dest).is_ok() {
            return Ok(Kind::Hardlink);
        }
        write_new(dest, |out| {
            io::copy(&mut File::open(&self.exe)?, out).map(|_| ())
        })?;
        Ok(Kind::Copy)
    }
}

enum Request {
    Install(String, Origin, Option<PathBuf>),
    Remove,
    Skip(String),
}
use Request::*;
type Plan = Vec<(String, Request)>;

fn add(reg: &Registry, data: &Manifest, args: &[OsString]) -> Result<Plan> {
    let mut seen = BTreeMap::new();
    let mut plan = vec![];
    for arg in args {
        let raw = arg.to_str().ok_or("invalid UTF-8 server name")?;
        let matches = |c: &String| {
            let stem = exe_stem(c.as_ref()).unwrap_or(c);
            stem.eq_ignore_ascii_case(raw)
        };
        let by_exe = |s: &&ServerSpec| s.command.first().is_some_and(matches);
        let s = reg.canonical_name(raw).and_then(|n| reg.server_spec(n)).or_else(|| reg.server_specs().values().find(by_exe))
            .ok_or_else(|| format!("unknown language server {raw:?}; define it under \"servers\" in user config.json first so structured-tools knows its LSP invocation"))?;
        let server = &s.name;
        ensure!(s.enabled, "server {server:?} is disabled in user config");
        let prog = s.command.first().map_or("", String::as_str);
        ensure!(!prog.is_empty(), "server {server:?} has an empty command");
        ensure!(
            Path::new(prog).components().count() == 1,
            "server {server:?} uses explicit path {prog:?}; configure your editor with `structured-tools lsp -- {prog}` instead of a PATH shim"
        );
        let mut name = shim_name(prog)?;
        if let Some(prev) = seen.insert(key(name), server) {
            ensure!(prev == server, "shim {name:?} conflicts with {prev:?}");
            continue;
        }
        let path = match reg.discover_server_for_sync(s) {
            Found(p, _) => p,
            NotFound(msg) => return Err(format!("cannot add shim {name:?}: {msg} (install the server first so the shim does not shadow editor fallback)").into()),
            Indeterminate(e) => return Err(e),
        };
        if let Some((stored, e)) = data.lookup(name) {
            let prev = &e.server;
            ensure!(prev == server, "shim {stored:?} already mapped to {prev:?}");
            name = stored;
        }
        plan.push((name.into(), Install(server.clone(), Manual, Some(path))));
    }
    Ok(plan)
}

fn remove(reg: Option<&Registry>, data: &Manifest, args: &[OsString]) -> Result<Plan> {
    if args[0] == "--all" {
        return Ok(data.shims.keys().map(|n| (n.clone(), Remove)).collect());
    }
    let mut plan = vec![];
    let entries = data.shims.iter();
    for arg in args {
        let raw = arg.to_str().ok_or("invalid UTF-8 shim name")?;
        let alias = reg.and_then(|r| r.canonical_name(raw));
        let direct = |e: &Entry| e.server.eq_ignore_ascii_case(raw);
        let canonical = |e: &Entry| Some(e.server.as_str()) == alias;
        let (name, _) = data
            .lookup(raw)
            .or_else(|| entries.clone().find(|(_, e)| direct(e)))
            .or_else(|| entries.clone().find(|(_, e)| canonical(e)))
            .ok_or_else(|| format!("managed shim {raw:?} is not installed"))?;
        if !plan.iter().any(|(n, _)| n == name) {
            plan.push((name.clone(), Remove));
        }
    }
    Ok(plan)
}

fn sync(reg: &Registry, data: &Manifest, prune: bool) -> Plan {
    let mut found: BTreeMap<_, (&ServerSpec, PathBuf)> = BTreeMap::new();
    let mut errors = BTreeMap::new();
    // tsc is mostly run as a compiler. Only add its launcher on request.
    let shared = |s: &&ServerSpec| s.enabled && s.name != "tsc";
    for spec in reg.server_specs().values().filter(shared) {
        let Some(name) = eligible(&spec.name, &spec.command) else {
            continue;
        };
        match reg.discover_server_for_sync(spec) {
            Found(p, _) => {
                let priority = found.get(name).map(|(s, _)| s.priority);
                if priority.is_none_or(|v| spec.priority > v) {
                    found.insert(name, (spec, p));
                }
            }
            Indeterminate(e) => {
                errors.insert(name, e.to_string());
            }
            _ => {}
        }
    }
    let existing = |name: &str, e: &Entry| {
        if let Some(err) = errors.get(name) {
            return Skip(err.clone());
        }
        let target = if let Some((_, p)) = found.get(name) {
            Some(p.clone())
        } else {
            let spec = reg.server_spec(&e.server);
            let discovery = spec.map(|s| reg.discover_server_for_sync(s));
            match discovery {
                Some(Indeterminate(err)) => return Skip(err.to_string()),
                _ if prune && e.origin == Sync => return Remove,
                Some(Found(p, _)) => Some(p),
                _ => None,
            }
        };
        Install(e.server.clone(), e.origin, target)
    };
    let mut plan = vec![];
    for (n, e) in &data.shims {
        plan.push((n.clone(), existing(n, e)));
    }
    for (name, (s, path)) in found {
        if data.lookup(name).is_none() {
            plan.push((name.into(), Install(s.name.clone(), Sync, Some(path))));
        }
    }
    plan
}

fn execute(store: &Store, data: &mut Manifest, plan: Plan, sync: bool, dry: bool) -> Result<()> {
    let dir = disp(&store.dir);
    let mut checked = Vec::new();
    for (name, request) in plan {
        let old = data.shims.get(&name);
        let state = match request {
            Skip(_) => Current,
            _ => store.state(&name, old)?,
        };
        if let (false, Conflict(r)) = (sync, &state) {
            let path = store.path(&name);
            let dest = disp(&path);
            let reason = match request {
                Remove => format!("refusing to remove {name:?}: {r} (remove or inspect manually)"),
                _ if old.is_none() => format!("refusing to overwrite unmanaged file {dest}"),
                _ => format!("conflict for {name:?}: {r}"),
            };
            return Err(reason.into());
        }
        checked.push((name, request, state));
    }
    let (mut added, mut updated, mut pruned, mut unchanged, mut conflicts) = (0, 0, 0, 0, 0);
    if dry {
        println!("dry-run snapshot for {dir} (no files modified):");
    }
    let mut apply = |name: &str, request, state| -> Result<()> {
        if let Skip(r) = request {
            match dry {
                true => println!("  ? {name} (indeterminate: {r})"),
                false => eprintln!("? {name}: skipped ({r})"),
            }
            return Ok(());
        }
        if let Conflict(r) = state {
            return Err(format!("conflict ({r})").into());
        }
        let old = data.shims.get(name);
        let path = store.path(name);
        let Install(server, origin, target) = request else {
            if !dry {
                match store.state(name, old)? {
                    Conflict(r) => return Err(format!("conflict ({r})").into()),
                    Missing => (),
                    _ => {
                        let what = if sync { "failed to prune" } else { "removing" };
                        optional(fs::remove_file(path))
                            .map_err(|e| format!("{what} {name}: {e}"))?;
                    }
                }
                data.shims.remove(name);
            }
            match (dry, sync) {
                (true, _) => println!("  - {name} (prune)"),
                (_, true) => println!("- {name} (pruned)"),
                _ => println!("removed {name}"),
            }
            pruned += 1;
            return Ok(());
        };
        let missing_target = target.is_none();
        let suffix = target.map_or_else(String::new, |p| format!(" -> {}", disp(&p)));
        let new = old.is_none();
        let promote = old.is_some_and(|e| e.origin != origin);
        if matches!(state, Current) && !promote || matches!(state, Missing) && missing_target {
            unchanged += 1;
            if !sync {
                println!("unchanged {name} (manual){suffix}");
            }
            return Ok(());
        }
        if dry {
            match state {
                _ if new => println!("  + {name}{suffix}"),
                Missing => println!("  ~ {name} (repair){suffix}"),
                _ => println!("  ~ {name} (update)"),
            }
        } else {
            // Create exclusively for missing paths. Recheck before replacing or promoting.
            let state = match state {
                Missing => Missing,
                _ => store.state(name, old)?,
            };
            let (kind, verb) = match state {
                Conflict(r) => return Err(format!("conflict ({r})").into()),
                Missing => (store.create(&path)?, if new { "added" } else { "repaired" }),
                Current if promote => (old.unwrap().kind, "promoted"),
                _ => (atomic(&path, |tmp| store.create(tmp))?, "updated"),
            };
            let source_exe = disp(&store.exe).to_string();
            let entry = Entry {
                server,
                origin,
                kind,
                source_exe,
                source_version: VERSION.into(),
                sha256: store.hash.clone(),
            };
            data.shims.insert(name.into(), entry);
            match (sync, new) {
                (false, _) => println!("{verb} {name} (manual){suffix}"),
                (_, true) => println!("+ {name}{suffix}"),
                _ => println!("~ {name} ({verb}){suffix}"),
            }
        }
        let count = if new { &mut added } else { &mut updated };
        *count += 1;
        Ok(())
    };
    let result = checked.into_iter().try_for_each(|(name, req, state)| {
        match apply(&name, req, state) {
            Ok(()) => return Ok(()),
            Err(e) if !sync => return Err(e),
            Err(e) if dry => println!("  ! {name} ({e})"),
            Err(e) => eprintln!("! {name}: {e}"),
        }
        conflicts += 1;
        Ok(())
    });
    let changes = added + updated + pruned;
    if dry && changes + conflicts == 0 {
        println!("  (no changes)");
    }
    let save = (!dry && changes > 0).then(|| data.save(&store.dir));
    result?;
    save.transpose()?;
    if sync && !dry {
        println!(
            "shim sync complete: {added} added, {updated} updated, {pruned} pruned, {unchanged} unchanged, {conflicts} conflicts"
        );
        if !paths().iter().any(|d| same_dir_path(d, &store.dir)) {
            println!("hint: prepend {dir} to PATH so editors discover shims automatically");
        }
        let ok = conflicts == 0;
        ensure!(ok, "shim sync finished with {conflicts} conflict(s)");
    }
    Ok(())
}

fn mise_install(path: &Path) -> bool {
    let roots = [
        env_dir("MISE_INSTALLS_DIR"),
        env_dir("MISE_INSTALL_STORE_DIR"),
        env_dir("MISE_DATA_DIR").map(|p| p.join("installs")),
    ];
    roots.iter().flatten().any(|r| path_starts_with(path, r))
        || path.ancestors().any(|p| {
            let name = |d: &Path| d.file_name().unwrap_or_default().to_ascii_lowercase();
            name(p) == "installs" && p.parent().is_some_and(|d| name(d) == "mise")
        })
}

fn status(store: &Store, reg: &Registry) -> Result<()> {
    let dir = &store.dir;
    let paths = paths();
    let position = |d: &Path| paths.iter().position(|p| same_dir_path(d, p));
    let pos = position(dir);
    let display = disp(dir);
    println!("Shim directory: {display}");
    match pos {
        Some(i) => println!("PATH status:    present (entry #{})", i + 1),
        None => println!(
            "PATH status:    NOT on PATH (prepend {display} before your tool manager / LSP bin dirs)"
        ),
    }
    let mise = mise_shims_dirs(user_home().as_deref());
    if let Some(ms) = mise.into_iter().find(|d| d.is_dir()) {
        let warning = "WARNING (mise shims appear before structured-tools shims on PATH)";
        let note = match (pos, position(&ms)) {
            (Some(s), Some(m)) if s < m => "ok (structured-tools shims precede mise shims)",
            (Some(_), Some(_)) => warning,
            (Some(_), None) => "ok (mise shims not on PATH)",
            (None, _) => "add structured-tools shim dir before mise shims on PATH",
        };
        println!("mise shims:     {} — {note}", disp(&ms));
        let raw = env::var_os("PATH");
        let activated = raw
            .iter()
            .flat_map(env::split_paths)
            .any(|p| mise_install(&p));
        if activated && !reg.extra_paths().iter().any(|p| same_dir_path(p, &ms)) {
            println!(
                "mise hint:      activated mise installs detected on PATH; pin \"extra_paths\": [\"{}\"] in user config.json so GUI editors and activated shells share one LSP session",
                disp(&ms)
            );
        }
    }
    let Some(data) = Manifest::read(dir).inspect_err(|e| println!("Manifest error: {e}"))? else {
        println!("Managed shims:  none (run `structured-tools shim sync` or `shim add <SERVER>`)");
        return Ok(());
    };
    if data.shims.is_empty() {
        println!("Managed shims:  none");
        return Ok(());
    }
    println!("\nManaged shims ({}):", data.shims.len());
    for (name, e) in data.shims {
        let mut states = vec![];
        match store.state(&name, Some(&e))? {
            Missing => states.push("missing-shim"),
            Stale => states.push("stale"),
            Conflict(r) => {
                states.push("conflict");
                eprintln!("  conflict detail ({name}): {r}");
            }
            Current => {}
        }
        let (state, target) = match reg.server_spec(&e.server) {
            None => ("unconfigured-server", "(server not in config)".into()),
            Some(s) if !s.enabled => ("disabled", "(disabled)".into()),
            Some(s) => match reg.discover_server_for_sync(s) {
                Found(p, _) => ("", disp(&p).to_string()),
                NotFound(_) => ("missing-target", "(missing target)".into()),
                Indeterminate(e) => ("indeterminate", format!("(error: {e})")),
            },
        };
        if !state.is_empty() {
            states.push(state);
        }
        let mut shadow = String::new();
        if let Some(p) = paths[..pos.unwrap_or(paths.len())]
            .iter()
            .filter_map(|d| resolve_in_dir(d, &name))
            .find(|p| !is_forbidden_shim_target(p, Some(dir)))
        {
            states.push("shadowed");
            shadow = format!(" (shadowed by {})", disp(&p));
        }
        if states.is_empty() {
            states.push("ok");
        }
        let state = states.join(", ");
        let origin = if e.origin == Sync { "sync" } else { "manual" };
        println!("  {name:<26} {origin:<6} [{state}] -> {target}{shadow}");
    }
    Ok(())
}

pub fn run_cli(args: &[OsString]) -> Result<()> {
    let cmd = args.first().and_then(|s| s.to_str()).unwrap_or("-h");
    let args = args.get(1..).unwrap_or_default();
    let has = |s: &str| args.iter().any(|a| a == s);
    match cmd {
        "-h" | "--help" => {
            println!(
                "structured-tools shim <COMMAND>\nManage PATH shims for transparent LSP multiplexing.\n\nCommands:\n  \
                dir                         Print the shim directory path\n  \
                status                      Show PATH order, mise hints, and managed shim health\n  \
                add <SERVER>...             Install or promote manual shims for configured servers\n  \
                remove <SERVER>... | --all  Remove managed shims\n  \
                sync [--prune] [--dry-run]  Create/refresh shims for discovered eligible LSPs"
            );
            return Ok(());
        }
        "dir" | "status" => ensure!(args.is_empty(), "unexpected arguments to `shim {cmd}`"),
        "add" | "remove" if args.is_empty() => {
            let all = if cmd == "remove" { " | --all" } else { "" };
            return Err(format!("usage: structured-tools shim {cmd} <SERVER>...{all}").into());
        }
        "remove" if args.len() > 1 && has("--all") => {
            return Err("`--all` cannot be combined with individual shim names".into());
        }
        "sync" => {
            if let Some(arg) = args.iter().find(|a| *a != "--dry-run" && *a != "--prune") {
                let msg = format!("unknown argument {arg:?} to `shim sync` (--prune, --dry-run)");
                return Err(msg.into());
            }
        }
        "add" | "remove" => (),
        _ => {
            let msg =
                format!("unknown shim subcommand {cmd:?}; run `structured-tools shim --help`");
            return Err(msg.into());
        }
    }
    let dir =
        shim_dir()?.ok_or("cannot determine shim directory; set STRUCTURED_TOOLS_SHIM_DIR")?;
    if cmd == "dir" {
        println!("{}", disp(&dir));
        return Ok(());
    }
    let reg = Registry::load_user_only(Env::system());
    let exe = normalize_abs(&env::current_exe()?)?;
    #[cfg(windows)]
    let hash = Some(sha256(File::open(&exe)?)?);
    #[cfg(unix)]
    let hash = None;
    let store = Store { dir, exe, hash };
    if cmd == "status" {
        return status(&store, &reg?);
    }
    let dry = cmd == "sync" && has("--dry-run");
    let _lock = (!dry).then(|| lock(&store.dir)).transpose()?;
    let mut data = Manifest::read(&store.dir)?.unwrap_or(Manifest {
        version: 1,
        shims: BTreeMap::new(),
    });
    let plan = match cmd {
        "add" => add(&reg?, &data, args)?,
        "remove" => remove(reg.ok().as_ref(), &data, args)?,
        _ => sync(&reg?, &data, has("--prune")),
    };
    if cmd == "remove" && plan.is_empty() {
        println!("no managed shims installed");
    }
    execute(&store, &mut data, plan, cmd == "sync", dry)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn nist() {
        let check = |s: &str, hex: &str| assert_eq!(sha256(s.as_bytes()).unwrap(), hex);
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        check("", hex);
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        check("abc", hex);
        let long = "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let hex = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";
        check(long, hex);
    }
    #[test]
    fn names() {
        for s in ["a🦀b", "foo.bar", "rust-analyzer"] {
            assert_eq!(shim_name(s).unwrap(), s);
        }
        #[cfg(windows)]
        assert_eq!(shim_name("kotlin-lsp.EXE").unwrap(), "kotlin-lsp");
        let bad =
            r"|.|..|../evil|a\b|a:b|CON|nul.exe|LPT1|a.|a | b|node|python3|mise|structured-tools";
        for s in bad.split('|') {
            assert!(shim_name(s).is_err(), "{s:?}");
        }
    }
    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn classifier() {
        for (cmd, yes, no) in [
            ("ra", "", "--version|--print-config-schema"),
            ("ra", "--log-file x", "analysis-stats .|--"),
            ("clangd", "--background-index", "--check=main.cpp"),
            ("gopls", "serve", "serve -listen=:37374"),
            ("gopls", "", "version|serve -remote=auto"),
            ("ts --stdio", "--stdio", "|--stdio=false|--stdio --version"),
            ("ts --stdio", "--stdio -- --help", "--stdio --socket=9999"),
            ("ruff server", "server", "check -"),
            ("taplo lsp stdio", "lsp stdio", "lsp tcp"),
            ("sql up -m stdio", "up -m stdio", "up -m ipc"),
            ("sql up --method stdio", "up --method=stdio", "up"),
            ("sql up -m stdio", "up -m=stdio", "up -m stdio -m socket"),
            ("fortls --custom", "--custom", "--other"),
        ] {
            let cmd = words(cmd);
            for (list, ok) in [(yes, true), (no, false)] {
                for arg in list.split('|') {
                    let args: Vec<_> = arg.split_whitespace().map(OsString::from).collect();
                    let got = multiplex(&cmd[0], &cmd, &args, false, OsStr::new(""));
                    assert_eq!(got, ok, "{cmd:?} {arg}");
                }
            }
        }
        assert!(!multiplex("ra", &[], &[], true, OsStr::new("")));
        assert!(!multiplex("ra", &[], &[], false, OsStr::new("1")));
    }
    #[test]
    fn sync_and_mise() {
        let yes = "rust-analyzer|kotlin-lsp --stdio|marksman server|terraform-ls serve|haskell-language-server-wrapper --lsp|mesonlsp --lsp";
        let no = "ruff server|biome lsp-proxy|dart language-server --protocol=lsp|solc --lsp|nu --lsp|fortls --lowercase_intrinsics|node server.js --stdio";
        for (list, ok) in [(yes, true), (no, false)] {
            for s in list.split('|') {
                let cmd = words(s);
                assert_eq!(eligible(&cmd[0], &cmd).is_some(), ok, "{s}");
            }
        }
        assert!(mise_install(Path::new("/opt/mise/installs/rust/1.0/bin")));
        assert!(!mise_install(Path::new("/opt/installs/mise/bin")));
        assert!(!mise_install(Path::new("/opt/mise/foo/installs/bin")));
    }
}
