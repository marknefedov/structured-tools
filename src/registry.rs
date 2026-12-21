use crate::lsp::{path_starts_with, same_dir_path, simplified};
use crate::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{cmp::Reverse, env, fs, io};

mod catalog;
type Associations = &'static [(&'static str, &'static str)];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Primary,
    Auxiliary,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Auxiliary => "auxiliary",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Env {
    pub path: Option<OsString>,
    pub user_config: Option<PathBuf>,
    pub tool_dirs: Vec<PathBuf>,
    pub overrides: BTreeMap<String, OsString>,
    pub shim_dir: Option<PathBuf>,
}

#[rustfmt::skip]
impl Env {
    pub fn system() -> Self {
        let overrides = env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v)))
            .filter(|(k, _)| k.starts_with("STRUCTURED_TOOLS_")).collect();
        Self {
            path: env::var_os("PATH"), user_config: user_config_path(), overrides,
            tool_dirs: common_tool_dirs(user_home().as_deref()), shim_dir: crate::shim::shim_dir().ok().flatten(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub(crate) fallback: Option<&'static str>,
    pub(crate) filenames: Option<Associations>,
    pub languages: BTreeMap<String, String>,
    pub root_markers: Vec<String>,
    pub require_marker: bool,
    pub role: Role,
    pub priority: i32,
    pub initialization_options: Option<Value>,
    pub enabled: bool,
    pub aliases: &'static [&'static str],
}

#[rustfmt::skip]
impl ServerSpec {
    fn new(command: &str, languages: &str, markers: &str, priority: i32) -> Self {
        let words = |s: &str| s.split_ascii_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let command = words(command);
        let languages = languages.split_ascii_whitespace().flat_map(|group| {
            let (keys, id) = group.split_once(':').unwrap_or((group, group));
            keys.split(',').map(move |k| (k.to_owned(), id.to_owned()))
        }).collect();
        Self {
            name: command.first().cloned().unwrap_or_default(), command, languages, priority,
            root_markers: words(markers), role: Role::Primary, enabled: true, require_marker: false,
            filenames: Some(&[]), fallback: None, aliases: &[], initialization_options: None,
        }
    }

    fn override_keys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.command.first().map(String::as_str)).chain(self.fallback)
    }

    pub fn language_id_for(&self, path: &Path) -> Option<&str> {
        let name = path.file_name()?.to_str()?;
        if let Some(files) = self.filenames {
            if let Some((_, id)) = files.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
                return Some(id);
            }
        } else if let Some(id) = self.languages.get(&name.to_ascii_lowercase()) {
            return Some(id);
        }
        self.languages.get(&path.extension()?.to_str()?.to_ascii_lowercase()).map(String::as_str)
    }

    pub fn workspace_root(&self, file: &Path, broker_root: &Path) -> Option<PathBuf> {
        let mut nearest = None;
        if !self.root_markers.is_empty() {
            let start = if file.is_dir() { file } else { file.parent().unwrap_or(broker_root) };
            for dir in start.ancestors().take_while(|d| path_starts_with(d, broker_root)) {
                for marker in &self.root_markers {
                    let path = simplified(dir).join(marker);
                    let workspace = match marker.as_str() {
                        "go.work" | "pnpm-workspace.yaml" | "settings.gradle" |
                        "settings.gradle.kts" | "global.json" => path.exists(),
                        "Cargo.toml" => is_cargo_workspace(&path),
                        _ => false,
                    };
                    if workspace { return Some(dir.to_owned()); }
                    if nearest.is_none() && path.exists() { nearest = Some(dir.to_owned()); }
                }
            }
        }
        nearest.or_else(|| (!self.require_marker).then(|| broker_root.to_owned()))
    }
}

fn is_cargo_workspace(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| {
        text.trim_start_matches('\u{feff}').lines().any(|line| {
            let s = line.split('#').next().unwrap_or_default().trim();
            s == "[workspace]" || (s.starts_with("[workspace.") && s.ends_with(']'))
        })
    })
}

#[derive(Clone, Debug)]
pub struct ResolvedServer {
    pub name: String,
    pub language_id: String,
    pub role: Role,
    pub priority: i32,
    pub command: Vec<OsString>,
    pub workspace_root: PathBuf,
    pub initialization_options: Option<Value>,
}

pub struct FileServers {
    pub primary: ResolvedServer,
    pub auxiliaries: Vec<ResolvedServer>,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum Patch<T> {
    #[default]
    #[serde(skip)]
    Missing,
    Null,
    Value(T),
}

// Fields other than initialization_options may be omitted, but cannot be null.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[rustfmt::skip]
#[derive(Default, Deserialize)]
#[serde(default)]
struct ConfigFile {
    #[serde(deserialize_with = "present")] trusted_projects: Option<Vec<String>>,
    #[serde(deserialize_with = "present")] allow_project_bins: Option<bool>,
    #[serde(deserialize_with = "present")] extra_paths: Option<Vec<String>>,
    servers: BTreeMap<String, ServerPatch>,
    #[serde(flatten)] _other: BTreeMap<String, serde::de::IgnoredAny>,
}

#[rustfmt::skip]
#[derive(Default, Deserialize)]
#[serde(default)]
struct ServerPatch {
    #[serde(deserialize_with = "present")] enabled: Option<bool>,
    #[serde(deserialize_with = "present")] command: Option<Vec<String>>,
    #[serde(deserialize_with = "present")] languages: Option<BTreeMap<String, String>>,
    extensions: Vec<String>,
    #[serde(deserialize_with = "present")] language_id: Option<String>,
    #[serde(deserialize_with = "present")] root_markers: Option<Vec<String>>,
    #[serde(deserialize_with = "present")] require_marker: Option<bool>,
    #[serde(deserialize_with = "present")] role: Option<Role>,
    #[serde(deserialize_with = "present")] priority: Option<i32>,
    initialization_options: Patch<Value>,
    #[serde(flatten)] _other: BTreeMap<String, serde::de::IgnoredAny>,
}

#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq)]
enum ConfigOrigin { User, TrustedProject, UntrustedProject }

#[rustfmt::skip]
impl ServerPatch {
    fn merge(self, mut spec: ServerSpec, base: &Path, origin: ConfigOrigin) -> Result<ServerSpec> {
        if origin == ConfigOrigin::UntrustedProject {
            ensure!(self.command.is_none(), "untrusted project cannot configure command");
            ensure!(matches!(self.initialization_options, Patch::Missing),
                "untrusted project cannot configure initialization_options");
        }
        if let Some(mut cmd) = self.command {
            ensure!(!cmd.is_empty() && cmd.iter().all(|s| !s.is_empty()), "invalid command");
            let path = Path::new(&cmd[0]);
            if path.components().count() > 1 && path.is_relative() {
                cmd[0] = normalize_abs(&base.join(path))?.into_os_string().into_string()
                    .map_err(|_| "command path must be UTF-8")?;
            }
            spec.command = cmd;
            spec.fallback = None;
        }
        let key = |k: &str| k.trim_start_matches('.').to_ascii_lowercase();
        if let Some(langs) = self.languages {
            ensure!(langs.values().all(|id| !id.is_empty()), "language IDs must be nonempty");
            spec.languages = langs.into_iter().map(|(k, v)| (key(&k), v)).collect();
            spec.filenames = None;
        }
        ensure!(self.language_id.as_deref() != Some(""), "language_id must be nonempty");
        for ext in self.extensions {
            let ext = key(&ext);
            ensure!(!ext.is_empty(), "extensions must be nonempty");
            spec.languages.insert(ext.clone(), self.language_id.clone().unwrap_or(ext));
        }
        spec.root_markers = self.root_markers.unwrap_or(spec.root_markers);
        spec.require_marker = self.require_marker.unwrap_or(spec.require_marker);
        spec.role = self.role.unwrap_or(spec.role);
        spec.priority = self.priority.unwrap_or(spec.priority);
        spec.enabled = self.enabled.unwrap_or(spec.enabled);
        spec.initialization_options = match self.initialization_options {
            Patch::Missing => spec.initialization_options,
            Patch::Null => None,
            Patch::Value(v) => Some(v),
        };
        ensure!(spec.root_markers.iter().all(|m| !m.is_empty()), "empty root marker");
        ensure!(!spec.require_marker || !spec.root_markers.is_empty(), "require_marker requires non-empty root_markers");
        ensure!(!spec.enabled || !spec.command.is_empty(), "must specify a command");
        Ok(spec)
    }
}

const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(30);
type Binary = (PathBuf, &'static str);
type Cache = HashMap<(String, PathBuf), (Instant, std::result::Result<Binary, String>)>;

pub enum DiscoveryOutcome {
    Found(PathBuf, &'static str),
    NotFound(String),
    Indeterminate(Error),
}

pub struct Registry {
    root: Option<PathBuf>,
    env: Env,
    allow_project_bins: bool,
    extra_paths: Vec<PathBuf>,
    servers: BTreeMap<String, ServerSpec>,
    cache: Mutex<Cache>,
}

#[rustfmt::skip]
impl Registry {
    pub fn load(root: &Path) -> Result<Self> { Self::load_with_env(root, Env::system()) }
    pub fn load_user_only(env: Env) -> Result<Self> { Self::load_inner(None, env) }
    pub fn load_with_env(root: &Path, env: Env) -> Result<Self> { Self::load_inner(Some(root), env) }

    fn load_inner(root: Option<&Path>, env: Env) -> Result<Self> {
        let mut reg = Self {
            root: root.map(canonical), env, allow_project_bins: false, extra_paths: vec![],
            servers: catalog::servers().into_iter().map(|s| (s.name.clone(), s)).collect(),
            cache: Mutex::default(),
        };
        let mut trusted = false;
        if let Some(path) = reg.env.user_config.clone().filter(|p| p.is_file()) {
            trusted = reg.apply_config(&path, ConfigOrigin::User)?;
        }
        if let Some(root) = &reg.root {
            let path = simplified(root).join(".structured-tools.json");
            let origin = if trusted { ConfigOrigin::TrustedProject } else { ConfigOrigin::UntrustedProject };
            if path.is_file() { reg.apply_config(&path, origin)?; }
        }
        Ok(reg)
    }

    fn apply_config(&mut self, path: &Path, origin: ConfigOrigin) -> Result<bool> {
        let base = simplified(path).parent().unwrap_or(Path::new(""));
        let read = || -> Result<ConfigFile> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
        let cfg = read().map_err(|e| e.context(path.display().to_string()))?;
        let mut trusted = false;
        if let Some(projects) = cfg.trusted_projects {
            ensure!(origin == ConfigOrigin::User, "only user configuration may set trusted_projects");
            for project in projects {
                let p = Path::new(&project);
                ensure!(p.is_absolute(), "trusted_projects requires absolute paths");
                trusted |= self.root.as_deref().is_some_and(|root| same_dir_path(root, &canonical(p)));
            }
        }
        if origin == ConfigOrigin::UntrustedProject {
            ensure!(cfg.allow_project_bins != Some(true), "untrusted project cannot enable allow_project_bins");
            ensure!(cfg.extra_paths.is_none(), "untrusted project cannot configure extra_paths");
        }
        self.allow_project_bins = cfg.allow_project_bins.unwrap_or(self.allow_project_bins);
        for dir in cfg.extra_paths.unwrap_or_default() {
            ensure!(!dir.is_empty(), "extra_paths entries must be nonempty");
            self.extra_paths.push(normalize_abs(&base.join(dir))?);
        }
        for (raw, patch) in cfg.servers {
            let name = self.canonical_name(&raw).unwrap_or(&raw).to_owned();
            let spec = self.servers.get(&name).cloned().unwrap_or_else(|| ServerSpec {
                name: name.clone(), filenames: None, ..ServerSpec::new("", "", "", 110)
            });
            let merged = patch.merge(spec, base, origin)
                .map_err(|e| e.context(format!("{}: {name}", path.display())))?;
            self.servers.insert(name, merged);
        }
        Ok(trusted)
    }

    fn root(&self) -> &Path { self.root.as_deref().expect("project registry required") }
    pub fn server_specs(&self) -> &BTreeMap<String, ServerSpec> { &self.servers }
    pub fn server_spec(&self, name: &str) -> Option<&ServerSpec> { self.servers.get(name) }
    pub fn extra_paths(&self) -> &[PathBuf] { &self.extra_paths }
    pub fn canonical_name<'a>(&'a self, name: &str) -> Option<&'a str> {
        self.server_spec(name).or_else(|| self.servers.values()
            .find(|s| s.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))).map(|s| s.name.as_str())
    }

    pub fn spec_by_command(&self, command: &[OsString]) -> Option<&ServerSpec> {
        let exe = Path::new(command.first()?);
        let stem = exe_stem(exe)?;
        let matches = |s: &str| s.eq_ignore_ascii_case(stem);
        self.servers.values().filter(|s| s.enabled && s.command.first().is_some_and(|c| {
            let program = exe_stem(Path::new(c)).unwrap_or(c);
            matches(program) || matches(&s.name) || s.fallback.is_some_and(matches)
                || exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(program))
        })).min_by_key(|s| (s.command[1..].iter().map(OsStr::new).ne(command[1..].iter().map(OsString::as_os_str)), !matches(&s.name)))
    }

    pub fn servers_for_file(&self, file: &Path, requested: Option<&str>) -> Result<FileServers> {
        if let Some(name) = requested {
            let primary = self.named(name, file, true)?;
            return Ok(FileServers { primary, auxiliaries: vec![] });
        }
        let mut resolved = vec![];
        let mut tried = vec![];
        for spec in self.servers.values().filter(|s| s.enabled) {
            let Some(id) = spec.language_id_for(file) else { continue };
            let Some(root) = spec.workspace_root(file, self.root()) else { continue };
            match self.resolve_spec(spec, id.to_owned(), root) {
                Ok(server) => resolved.push(server),
                Err(e) if spec.override_keys().any(|k| self.env.overrides.contains_key(&env_var_name(k))) => return Err(e),
                Err(_) => tried.push(spec.name.as_str()),
            }
        }
        if resolved.is_empty() {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            ensure!(!tried.is_empty(), "no language server configured for {name}; add one in user config or connect an editor via 'structured-tools lsp'");
            return Err(format!("cannot find a language server for {name} (tried: {}). Install one on PATH, configure it, or set STRUCTURED_TOOLS_<SERVER>", tried.join(", ")).into());
        }
        resolved.sort_by_key(|s| (s.role == Role::Auxiliary, Reverse(s.priority)));
        let primary = resolved.remove(0);
        resolved.retain(|s| s.role == Role::Auxiliary);
        Ok(FileServers { primary, auxiliaries: resolved })
    }

    pub fn resolve_by_name(&self, name: &str, dir: Option<&Path>) -> Result<ResolvedServer> {
        self.named(name, dir.unwrap_or(self.root()), false)
    }

    fn named(&self, name: &str, path: &Path, file: bool) -> Result<ResolvedServer> {
        let key = self.canonical_name(name).ok_or_else(|| format!("unknown language server {name:?}"))?;
        let spec = &self.servers[key];
        ensure!(spec.enabled, "language server {key:?} is disabled; set servers.{key}.enabled to true in config");
        let root = spec.workspace_root(path, self.root())
            .ok_or_else(|| format!("server {key:?} requires a root marker for {}", path.display()))?;
        let id = if file { spec.language_id_for(path).map(str::to_owned).unwrap_or_else(|| self.fallback_language_id(path)) }
                 else { String::new() };
        self.resolve_spec(spec, id, root)
    }

    fn resolve_spec(&self, s: &ServerSpec, language_id: String, workspace_root: PathBuf) -> Result<ResolvedServer> {
        let (exe, _) = Lookup::new(self, Some(&workspace_root)).binary(s)?;
        let command = std::iter::once(exe.into_os_string()).chain(s.command[1..].iter().map(OsString::from)).collect();
        Ok(ResolvedServer {
            name: s.name.clone(), language_id, role: s.role, priority: s.priority, command,
            workspace_root, initialization_options: s.initialization_options.clone(),
        })
    }

    pub fn available(&self) -> Vec<Value> {
        let mut lookup = Lookup::new(self, Some(self.root()));
        lookup.dirs.retain(|(dir, _)| !matches!(dir.try_exists(), Ok(false)));
        self.servers.values().filter(|s| s.enabled).filter_map(|s| {
            let (exe, source) = lookup.binary(s).ok()?;
            let files = s.filenames.unwrap_or_default().iter().map(|(k, _)| *k);
            let extensions: BTreeSet<_> = s.languages.keys().map(String::as_str).chain(files).collect();
            Some(json!({"name": s.name, "role": s.role.as_str(), "priority": s.priority,
                        "source": source, "executable": simplified(&exe), "extensions": extensions}))
        }).collect()
    }

    pub fn fallback_language_id(&self, path: &Path) -> String {
        self.servers.values().filter(|s| s.enabled)
            .filter_map(|s| Some((s, s.language_id_for(path)?)))
            .filter(|(s, _)| !s.require_marker || s.workspace_root(path, self.root()).is_some())
            .min_by_key(|(s, _)| (s.role == Role::Auxiliary, Reverse(s.priority)))
            .map(|(_, id)| id.to_owned()).unwrap_or_else(|| path.extension().or_else(|| path.file_name())
                .and_then(|s| s.to_str()).unwrap_or("plaintext").to_ascii_lowercase())
    }

    #[allow(dead_code)]
    pub fn clear_cache(&self) { self.cache.lock().unwrap().clear(); }

    pub fn discover_server_for_sync(&self, spec: &ServerSpec) -> DiscoveryOutcome {
        let mut lookup = Lookup::new(self, None);
        lookup.dirs.retain(|(dir, source)| *source != "path" || !is_repo_local_bin_dir(dir));
        lookup.discover(spec)
    }

    pub fn resolve_proxy_executable(&self, key: &str, workspace_root: &Path) -> Result<PathBuf> {
        let stem = exe_stem(Path::new(key)).unwrap_or(key);
        let spec = self.servers.values().find(|s| s.enabled && (s.name.eq_ignore_ascii_case(stem)
            || exe_stem(Path::new(&s.command[0])).is_some_and(|c| c.eq_ignore_ascii_case(stem))));
        Lookup::new(self, Some(workspace_root)).launcher(key, spec, false)
    }

    pub fn resolve_shim_executable(&self, server_name: &str, launcher: &str, workspace_root: &Path) -> Result<PathBuf> {
        Lookup::new(self, Some(workspace_root)).launcher(launcher, self.server_spec(server_name), true)
    }

    pub fn resolve_passthrough_executable(&self, server_name: Option<&str>, launcher: &str) -> Result<PathBuf> {
        Lookup::new(self, None).launcher(launcher, server_name.and_then(|n| self.server_spec(n)), false)
    }
}

struct Lookup<'a> {
    reg: &'a Registry,
    workspace: Option<&'a Path>,
    dirs: Vec<(PathBuf, &'static str)>,
}

#[rustfmt::skip]
impl<'a> Lookup<'a> {
    fn new(reg: &'a Registry, workspace: Option<&'a Path>) -> Self {
        let mut dirs: Vec<_> = reg.extra_paths.iter().cloned().map(|d| (d, "config")).collect();
        if reg.allow_project_bins && let (Some(ws), Some(root)) = (workspace, reg.root.as_deref()) {
            dirs.extend(project_bin_dirs(ws, root).into_iter().map(|d| (d, "project_bin")));
        }
        if let Some(path) = &reg.env.path {
            dirs.extend(env::split_paths(path).filter(|p| p.is_absolute()).map(|d| (d, "path")));
        }
        dirs.extend(reg.env.tool_dirs.iter().cloned().map(|d| (d, "tool_dir")));
        Self { reg, workspace, dirs }
    }

    fn eligible(&self, file: &Path, source: &str) -> bool {
        if is_forbidden_shim_target(file, self.reg.env.shim_dir.as_deref()) { return false; }
        if !self.reg.allow_project_bins && self.workspace.is_some() && matches!(source, "path" | "tool_dir")
            && let Some(root) = &self.reg.root {
            return !path_starts_with(file, root) && !path_starts_with(&canonical(file), root);
        }
        true
    }

    fn discover(&self, spec: &ServerSpec) -> DiscoveryOutcome {
        let Some(program) = spec.command.first().filter(|s| !s.is_empty()) else { return DiscoveryOutcome::NotFound(format!("empty command for {}", spec.name)) };
        let fallback = spec.fallback.filter(|_| self.workspace.is_some());
        let keys = spec.override_keys().take(2).chain(fallback);
        let lsp = spec.command.get(1).is_some_and(|a| a == "--lsp");
        match self.resolve(program, keys, fallback) {
            Ok(Some((file, source))) if spec.name == "tsc" && lsp && source != "env" && !native_typescript(&file) =>
                DiscoveryOutcome::NotFound("tsc --lsp needs TypeScript 7 or later".into()),
            Ok(Some((file, source))) => DiscoveryOutcome::Found(file, source),
            Ok(None) => DiscoveryOutcome::NotFound(format!("cannot find {program} on PATH. Install it or set {}", env_var_name(&spec.name))),
            Err(e) => DiscoveryOutcome::Indeterminate(e),
        }
    }

    fn binary(&self, spec: &ServerSpec) -> Result<Binary> {
        let key = (spec.name.clone(), self.workspace.unwrap().to_owned());
        let cache = &self.reg.cache;
        let cached = cache.lock().unwrap().get(&key).cloned();
        match cached {
            Some((_, Ok((file, source)))) if executable(&file).unwrap_or(false) && self.eligible(&file, source) => return Ok((file, source)),
            Some((at, Err(msg))) if at.elapsed() < NEGATIVE_CACHE_TTL => return Err(msg.into()),
            _ => {}
        }
        let result = match self.discover(spec) {
            DiscoveryOutcome::Found(p, source) => Ok((p, source)),
            DiscoveryOutcome::NotFound(msg) => Err(msg),
            DiscoveryOutcome::Indeterminate(e) => return Err(e),
        };
        cache.lock().unwrap().insert(key, (Instant::now(), result.clone()));
        result.map_err(Error::from)
    }

    fn launcher(&self, key: &str, spec: Option<&ServerSpec>, shim: bool) -> Result<PathBuf> {
        let mut program = key;
        if let Some(s) = spec.filter(|s| s.enabled && self.workspace.is_some()) {
            let configured = Path::new(&s.command[0]);
            let stem = exe_stem(Path::new(key)).unwrap_or(key);
            let matches = exe_stem(configured).is_some_and(|c| c.eq_ignore_ascii_case(stem));
            ensure!(!shim || matches, "configured launcher {:?} is incompatible with shim {key:?}", s.command[0]);
            if matches && configured.components().count() > 1 { program = &s.command[0]; }
        }
        let keys = std::iter::once(key).chain(spec.map(|s| s.name.as_str()));
        self.resolve(program, keys, None)?.map(|(p, _)| p)
            .ok_or_else(|| format!("cannot find {program} on PATH. Install it or set {}", env_var_name(key)).into())
    }

    fn resolve<'b>(&self, program: &str, keys: impl Iterator<Item = &'b str>, fallback: Option<&str>) -> Result<Option<Binary>> {
        for var in keys.map(env_var_name) {
            if let Some(raw) = self.reg.env.overrides.get(&var) {
                let path = Path::new(raw);
                ensure!(path.is_absolute(), "{var} must be an absolute executable path");
                let path = normalize_abs(path)?;
                ensure!(executable(&path)?, "{var} must be an absolute executable path");
                ensure!(self.eligible(&path, "env"), "{var} points to a structured-tools shim");
                return Ok(Some((path, "env")));
            }
        }
        let raw = Path::new(program);
        if raw.components().count() > 1 {
            let path = normalize_abs(raw)?;
            let Some(file) = probe_path(&path)? else { return Ok(None) };
            ensure!(self.eligible(&file, "config"), "configured executable points to a structured-tools shim");
            return Ok(Some((file, "config")));
        }
        let mut error = None;
        let mut probe = |(dir, source): &(PathBuf, &'static str), name: &str| match resolve_in_dir_checked(dir, name) {
            Ok(Some(p)) if self.eligible(&p, source) => Some((p, *source)),
            Err(e) => { error.get_or_insert_with(|| Error::from(e).context(format!("probing {}", dir.display()))); None }
            _ => None,
        };
        // Local directories win individually. Search all of PATH for the preferred name before its fallback.
        let names = std::iter::once(program).chain(fallback);
        let (local, global) = self.dirs.split_at(self.dirs.partition_point(|(_, s)| matches!(*s, "config" | "project_bin")));
        let (path, tools) = global.split_at(global.partition_point(|(_, s)| *s == "path"));
        let local = local.iter().flat_map(|d| names.clone().map(move |n| (d, n)));
        let global = [path, tools].into_iter().flat_map(|dirs| {
            names.clone().flat_map(move |n| dirs.iter().map(move |d| (d, n)))
        });
        if let Some((file, source)) = local.chain(global).find_map(|(d, n)| probe(d, n)) {
            return Ok(Some((normalize_abs(&file)?, source)));
        }
        error.map_or(Ok(None), Err)
    }
}

// typescript-language-server drives tsserver.js, which TypeScript 7 no longer
// ships. Its compiler has a server built in. Read the package next to the
// executable instead of running it.
fn native_typescript(exe: &Path) -> bool {
    let real = canonical(exe);
    let package = real.ancestors().skip(1).take(4).find_map(|dir| {
        let direct = dir.join("package.json");
        // Windows and pnpm launchers sit beside node_modules.
        let nested = dir.join("node_modules/typescript/package.json");
        [direct, nested].into_iter().find_map(|p| {
            let data: Value = serde_json::from_slice(&fs::read(p).ok()?).ok()?;
            (data["name"] == "typescript").then_some(data)
        })
    });
    package
        .and_then(|p| {
            p["version"]
                .as_str()?
                .split('.')
                .next()?
                .parse::<u32>()
                .ok()
        })
        .is_some_and(|major| major >= 7)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

pub fn normalize_abs(path: &Path) -> Result<PathBuf> {
    Ok(crate::lsp::normalize_abs(&std::path::absolute(path)?))
}

pub fn exe_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    #[cfg(windows)]
    if let Some(ext) = path.extension().and_then(|s| s.to_str())
        && matches!(ext.to_ascii_lowercase().as_str(), "exe" | "cmd" | "bat")
    {
        return path.file_stem()?.to_str();
    }
    Some(name)
}

#[rustfmt::skip]
pub fn is_forbidden_shim_target(candidate: &Path, shim_dir: Option<&Path>) -> bool {
    let shim = |p: &Path| p.parent().zip(shim_dir).is_some_and(|(a, b)| same_dir_path(a, b));
    if shim(candidate) { return true; }
    let Ok(exe) = env::current_exe() else { return false };
    let is_self = exe_stem(&exe).is_some_and(|s| s.eq_ignore_ascii_case("structured-tools"));
    (is_self || shim(&exe)) && same_dir_path(&exe, candidate)
}

fn is_repo_local_bin_dir(dir: &Path) -> bool {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_ascii_lowercase();
    let parent = name(dir.parent().unwrap_or(dir));
    let bin = name(dir);
    (parent == "node_modules" && bin == ".bin")
        || ((parent == "venv" || parent == ".venv") && (bin == "bin" || bin == "scripts"))
}

fn probe_path(path: &Path) -> io::Result<Option<PathBuf>> {
    match (path.parent(), path.file_name().and_then(|s| s.to_str())) {
        (Some(dir), Some(key)) => resolve_in_dir_checked(dir, key),
        _ => Ok(None),
    }
}

pub fn resolve_command_path(base_dir: &Path, raw: &Path) -> Result<PathBuf> {
    let path = normalize_abs(&simplified(base_dir).join(raw))?;
    probe_path(&path)?
        .ok_or_else(|| format!("configured executable not found: {}", path.display()).into())
}

pub fn env_var_name(key: &str) -> String {
    let key = key.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    format!("STRUCTURED_TOOLS_{}", key.to_ascii_uppercase())
}

pub fn user_home() -> Option<PathBuf> {
    #[cfg(windows)]
    return abs_env_dir("USERPROFILE").or_else(|| abs_env_dir("HOME"));
    #[cfg(not(windows))]
    abs_env_dir("HOME")
}

fn abs_env_dir(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn user_config_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("STRUCTURED_TOOLS_CONFIG").filter(|p| !p.is_empty()) {
        return Some(path.into());
    }
    let file = "structured-tools/config.json";
    abs_env_dir(DIRS.0)
        .map(|p| p.join(file))
        .filter(|p| !cfg!(windows) || p.is_file())
        .or_else(|| Some(user_home()?.join(".config").join(file)))
}

#[rustfmt::skip]
fn project_bin_dirs(workspace: &Path, root: &Path) -> Vec<PathBuf> {
    let ws = canonical(workspace);
    let start = if path_starts_with(&ws, root) { &ws } else { root };
    let bin = if cfg!(windows) { "Scripts" } else { "bin" };
    start.ancestors().take_while(|d| path_starts_with(d, root)).flat_map(|d| {
        let d = simplified(d);
        [d.join("node_modules/.bin"), d.join(".venv").join(bin), d.join("venv").join(bin)]
    }).collect()
}

#[cfg(windows)]
const DIRS: (&str, &str, &str) = ("APPDATA", "LOCALAPPDATA", "AppData/Local");
#[cfg(not(windows))]
const DIRS: (&str, &str, &str) = ("XDG_CONFIG_HOME", "XDG_DATA_HOME", ".local/share");

#[rustfmt::skip]
pub fn mise_shims_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    [abs_env_dir("MISE_SHIMS_DIR"), abs_env_dir("MISE_DATA_DIR").map(|p| p.join("shims")),
     abs_env_dir(DIRS.1).map(|p| p.join("mise/shims")), home.map(|h| h.join(DIRS.2).join("mise/shims"))]
        .into_iter().flatten().filter(|p| p.is_absolute() && seen.insert(p.clone())).collect()
}

#[rustfmt::skip]
fn common_tool_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    if env::var_os("STRUCTURED_TOOLS_NO_TOOL_DIRS").is_some() { return vec![]; }
    let mut dirs = mise_shims_dirs(home);
    let mason = if cfg!(windows) { "nvim-data/mason/bin" } else { "nvim/mason/bin" };
    if let Some(local) = abs_env_dir(DIRS.1) {
        dirs.push(local.join(mason));
        if cfg!(windows) { dirs.push(local.join("pnpm")); }
    }
    dirs.extend(abs_env_dir("CARGO_HOME").map(|p| p.join("bin")));
    dirs.extend(abs_env_dir("GOBIN"));
    if let Some(paths) = env::var_os("GOPATH") {
        dirs.extend(env::split_paths(&paths).map(|p| p.join("bin")));
    }
    #[cfg(windows)]
    dirs.extend(abs_env_dir("APPDATA").map(|p| p.join("npm")));
    if let Some(home) = home {
        dirs.push(home.join(DIRS.2).join(mason));
        for bin in [".cargo/bin", "go/bin", ".local/bin", ".bun/bin", ".npm-global/bin", ".local/share/pnpm", ".yarn/bin"] {
            dirs.push(home.join(bin));
        }
    }
    let mut seen = BTreeSet::new();
    dirs.retain(|p| p.is_absolute() && seen.insert(p.clone()));
    dirs
}

fn resolve_in_dir_checked(dir: &Path, key: &str) -> io::Result<Option<PathBuf>> {
    let suffixes: &[&str] = if cfg!(windows) && exe_stem(Path::new(key)) == Some(key) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for suffix in suffixes {
        let file = dir.join(format!("{key}{suffix}"));
        if executable(&file)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

pub fn resolve_in_dir(dir: &Path, key: &str) -> Option<PathBuf> {
    resolve_in_dir_checked(dir, key).ok().flatten()
}

fn executable(path: &Path) -> io::Result<bool> {
    use io::ErrorKind::{NotADirectory, NotFound};
    match path.metadata() {
        Ok(meta) => Ok(is_executable_meta(path, &meta)),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(false),
        Err(e) => Err(e),
    }
}

fn is_executable_meta(path: &Path, meta: &fs::Metadata) -> bool {
    if !meta.is_file() || path.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        exe_stem(path) != path.file_name().and_then(|n| n.to_str())
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static ID: AtomicUsize = AtomicUsize::new(0);
            let dir = env::temp_dir().join(format!("st-reg-{}-{}", std::process::id(), ID.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&dir).unwrap();
            fs::create_dir(dir.join("repo")).unwrap();
            Self(simplified(&dir.canonicalize().unwrap()).to_owned())
        }
        fn repo(&self) -> PathBuf { self.0.join("repo") }
        fn config(&self, user: Value, project: Value) -> Result<Registry> {
            let path = self.0.join("user.json");
            fs::write(&path, user.to_string())?;
            fs::write(self.repo().join(".structured-tools.json"), project.to_string())?;
            Registry::load_with_env(&self.repo(), Env { user_config: Some(path), ..Env::default() })
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn exe(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        fs::write(&file, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        file
    }

    #[test]
    fn catalog_invariants() {
        let reg = Registry::load_user_only(Env::default()).unwrap();
        assert_eq!(reg.servers.len(), 225);
        let mut names = BTreeSet::new();
        let mut priorities = BTreeSet::new();
        for s in reg.servers.values() {
            for name in std::iter::once(s.name.as_str()).chain(s.aliases.iter().copied()) {
                assert!(names.insert(name) && name == name.to_ascii_lowercase());
            }
            assert!(s.priority < 110 && (!s.require_marker || !s.root_markers.is_empty()));
            assert!(s.root_markers.iter().all(|m| !m.is_empty() && m != ".git" && !m.contains(['*', '?', '/', '\\'])));
            for cmd in std::iter::once(s.command[0].as_str()).chain(s.fallback) {
                assert!(!cmd.is_empty() && cmd.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)));
            }
            let files = s.filenames.unwrap();
            assert!(!s.languages.is_empty() || !files.is_empty());
            if s.enabled && s.role == Role::Primary {
                for key in s.languages.keys() { assert!(priorities.insert((false, key.as_str(), s.priority))); }
                for &(key, _) in files { assert!(priorities.insert((true, key, s.priority))); }
            }
        }
        assert_eq!(reg.servers["rumdl"].root_markers, [".rumdl.toml", "rumdl.toml"]);
        assert_eq!(reg.servers["kotlin-language-server"].root_markers, reg.servers["jdtls"].root_markers);
        assert_eq!(reg.servers["taplo"].language_id_for(Path::new("Cargo.lock")), Some("toml"));
        assert_eq!(reg.canonical_name("TSserver"), Some("typescript-language-server"));
        assert_eq!(reg.servers["typescript-language-server"].initialization_options.as_ref().unwrap()
            ["tsserver"]["useSyntaxServer"], "never");
        let ada = ["ada_language_server".into(), "--language-gpr".into()];
        assert_eq!(reg.spec_by_command(&ada).unwrap().name, "ada-gpr-language-server");
    }

    #[test]
    fn ancestor_workspaces_override_nested_packages() {
        let tmp = Temp::new();
        let root = tmp.repo();
        let sub = root.join("child");
        fs::create_dir(&sub).unwrap();
        let reg = Registry::load_with_env(&root, Env::default()).unwrap();
        for (server, local, outer) in [
            ("rust-analyzer", "Cargo.toml", "Cargo.toml"), ("gopls", "go.mod", "go.work"),
            ("vtsls", "package.json", "pnpm-workspace.yaml"), ("jdtls", "pom.xml", "settings.gradle"),
            ("kotlin-lsp", "build.gradle", "settings.gradle.kts"), ("csharp-ls", "Directory.Build.props", "global.json"),
        ] {
            let spec = &reg.servers[server];
            fs::write(sub.join(local), "[package]").unwrap();
            assert_eq!(spec.workspace_root(&sub, &root), Some(sub.clone()));
            fs::write(root.join(outer), "\u{feff}[workspace.dependencies] # workspace").unwrap();
            assert_eq!(spec.workspace_root(&sub, &root), Some(root.clone()));
            fs::remove_file(root.join(outer)).unwrap();
        }
        assert!(reg.resolve_by_name("deno", None).unwrap_err().to_string().contains("root marker"));
        assert!(project_bin_dirs(&tmp.0, &root).iter().all(|d| d.starts_with(&root)));
    }

    #[test]
    fn only_a_user_can_grant_trust() {
        let tmp = Temp::new();
        let trust = json!({"trusted_projects":[tmp.repo()]});
        assert!(tmp.config(json!({"trusted_projects":["."]}), json!({})).is_err());
        assert!(tmp.config(trust.clone(), trust.clone()).is_err());
        for project in [
            trust, json!({"allow_project_bins":true}), json!({"extra_paths":[]}),
            json!({"servers":{"ruff":{"command":["x"]}}}),
            json!({"servers":{"ruff":{"initialization_options":null}}}),
        ] {
            assert!(tmp.config(json!({}), project).is_err());
        }
    }

    #[test]
    fn merge_uses_the_config_directory_and_distinguishes_null() {
        let tmp = Temp::new();
        let user_exe = exe(&tmp.0.join("bin"), "tool");
        let project_exe = exe(&tmp.repo().join("bin"), "tool");
        let user = json!({"trusted_projects":[tmp.repo()], "extra_paths":["bin"], "servers":{
            "custom":{"command":["./bin/tool","arg"],"extensions":[".ABC"],"initialization_options":{"x":1}}
        }});
        let reg = tmp.config(user.clone(), json!({"servers":{"custom":{"priority":42}}})).unwrap();
        let server = reg.servers_for_file(&tmp.repo().join("test.abc"), None).unwrap().primary;
        assert_eq!(server.command[0], user_exe);
        assert_eq!(server.initialization_options, Some(json!({"x":1})));
        assert_eq!(server.priority, 42);
        assert_eq!(reg.extra_paths(), [tmp.0.join("bin")]);
        let reg = tmp.config(user, json!({"servers":{"custom":{"command":["bin/tool"],"initialization_options":null}}})).unwrap();
        let server = reg.resolve_by_name("custom", None).unwrap();
        assert_eq!(server.command[0], project_exe);
        assert!(server.initialization_options.is_none());
    }

    #[test]
    fn invalid_patches_leave_the_original_server_intact() {
        let tmp = Temp::new();
        let mut reg = Registry::load_user_only(Env::default()).unwrap();
        let path = tmp.0.join("user.json");
        for patch in [json!({"language_id":""}), json!({"language_id":null}), json!({"language_id":1}),
                      json!({"command":[]}), json!({"require_marker":true,"root_markers":[]}), json!([])] {
            fs::write(&path, json!({"servers":{"ruff":patch}}).to_string()).unwrap();
            assert!(reg.apply_config(&path, ConfigOrigin::User).is_err());
            assert_eq!(reg.servers["ruff"].command, ["ruff", "server"]);
        }
    }

    #[test]
    fn lookup_order_shims_and_project_bin_opt_in() {
        let tmp = Temp::new();
        let root = tmp.repo();
        let local = root.join("node_modules/.bin");
        let shims = tmp.0.join("shims");
        let bin = tmp.0.join("bin");
        let tools = tmp.0.join("tools");
        let shim = exe(&shims, "ruff");
        let local_exe = exe(&local, "ruff");
        let global = exe(&bin, "ruff");
        let tool = exe(&tools, "ruff");
        let env = Env { path: Some(env::join_paths([&shims, &local, &bin]).unwrap()),
                        tool_dirs: vec![tools], shim_dir: Some(shims), ..Env::default() };
        let mut reg = Registry::load_with_env(&root, env).unwrap();
        let resolve = |r: &Registry| r.resolve_proxy_executable("ruff", &root).unwrap();
        assert_eq!(resolve(&reg), global);
        assert!(matches!(reg.discover_server_for_sync(&reg.servers["ruff"]), DiscoveryOutcome::Found(p, "path") if p == global));
        reg.allow_project_bins = true;
        assert_eq!(resolve(&reg), local_exe);
        reg.extra_paths.push(bin);
        assert_eq!(resolve(&reg), global);
        reg.env.overrides.insert(env_var_name("ruff"), tool.clone().into_os_string());
        assert_eq!(resolve(&reg), tool);
        reg.env.overrides.insert(env_var_name("ruff"), shim.into_os_string());
        assert!(matches!(reg.discover_server_for_sync(&reg.servers["ruff"]), DiscoveryOutcome::Indeterminate(_)));
    }

    #[test]
    fn cache_expires_revalidates_and_retries_indeterminate_failures() {
        let tmp = Temp::new();
        let bin = tmp.0.join("bin");
        let mut reg = Registry::load_with_env(&tmp.repo(), Env { tool_dirs: vec![bin.clone()], ..Env::default() }).unwrap();
        let resolve = |r: &Registry| r.resolve_by_name("sqls", None);
        assert!(resolve(&reg).is_err());
        let binary = exe(&bin, "sqls");
        assert!(resolve(&reg).is_err());
        assert_eq!(NEGATIVE_CACHE_TTL, Duration::from_secs(30));
        reg.cache.lock().unwrap().values_mut().next().unwrap().0 -= NEGATIVE_CACHE_TTL;
        assert_eq!(resolve(&reg).unwrap().command[0], binary);
        let local = exe(&tmp.repo(), "sqls");
        reg.cache.lock().unwrap().values_mut().next().unwrap().1 = Ok((local, "tool_dir"));
        assert_eq!(resolve(&reg).unwrap().command[0], binary);
        fs::remove_file(binary).unwrap();
        assert!(resolve(&reg).is_err());
        reg.clear_cache();
        reg.env.overrides.insert(env_var_name("sqls"), "relative".into());
        assert!(resolve(&reg).unwrap_err().to_string().contains("STRUCTURED_TOOLS_SQLS"));
        assert!(reg.cache.lock().unwrap().is_empty());
        reg.env.overrides.clear();
        exe(&bin, "sqls");
        assert!(resolve(&reg).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn cached_symlink_cannot_switch_to_a_project_binary() {
        let tmp = Temp::new();
        let bin = tmp.0.join("bin");
        let binary = exe(&bin, "sqls");
        let reg = Registry::load_with_env(&tmp.repo(), Env { tool_dirs: vec![bin], ..Env::default() }).unwrap();
        assert!(reg.resolve_by_name("sqls", None).is_ok());
        fs::remove_file(&binary).unwrap();
        std::os::unix::fs::symlink(exe(&tmp.repo(), "sqls"), binary).unwrap();
        assert!(reg.resolve_by_name("sqls", None).is_err());
    }

    #[test]
    fn platform_executables() {
        let tmp = Temp::new();
        assert_eq!(exe_stem(Path::new("éabc")), Some("éabc"));
        let file = exe(&tmp.0, "valid");
        assert_eq!(resolve_in_dir(&tmp.0, "valid"), Some(file));
        let bad = tmp.0.join("bad.txt");
        fs::write(&bad, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bad, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(!executable(&bad).unwrap());
        #[cfg(windows)]
        {
            assert_eq!(exe_stem(Path::new("é.CmD")), Some("é"));
            assert!(path_starts_with(&tmp.repo().join("bin"), &tmp.0.join("REPO")));
            assert!(!path_starts_with(&tmp.0.join("repo-other"), &tmp.repo()));
        }
    }
}
