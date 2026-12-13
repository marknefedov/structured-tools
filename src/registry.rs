//! Layered language-server catalog, user/project configuration, trust policy,
//! and cached binary discovery across PATH, tool directories, and IDE extensions.
use crate::lsp::{file_uri, same_dir_path, simplified};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub home: Option<PathBuf>,
    pub user_config: Option<PathBuf>,
    pub scan_tool_dirs: bool,
    pub tool_dirs: Vec<PathBuf>,
    pub overrides: BTreeMap<String, OsString>,
    pub shim_dir: Option<PathBuf>,
}

impl Env {
    pub fn system() -> Self {
        let home = user_home();
        let tool_dirs = common_tool_dirs(home.as_deref());
        let mut overrides = BTreeMap::new();
        for (k, v) in env::vars_os() {
            if let Some(s) = k.to_str()
                && s.starts_with("STRUCTURED_TOOLS_")
            {
                overrides.insert(s.to_owned(), v);
            }
        }
        let shim_dir = crate::shim::shim_dir().ok().flatten();
        Self {
            path: env::var_os("PATH"),
            home,
            user_config: user_config_path(),
            scan_tool_dirs: env::var_os("STRUCTURED_TOOLS_NO_TOOL_DIRS").is_none(),
            tool_dirs,
            overrides,
            shim_dir,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub languages: BTreeMap<String, String>,
    pub root_markers: Vec<String>,
    pub require_marker: bool,
    pub role: Role,
    pub priority: i32,
    pub initialization_options: Option<Value>,
    pub enabled: bool,
    pub vscode_extensions: &'static [&'static str],
    pub aliases: &'static [&'static str],
}

impl ServerSpec {
    pub fn language_id_for(&self, path: &Path) -> Option<&str> {
        if let Some(name) = path.file_name().and_then(|s| s.to_str())
            && let Some(id) = self.languages.get(&name.to_ascii_lowercase())
        {
            return Some(id.as_str());
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())?
            .to_ascii_lowercase();
        self.languages.get(&ext).map(String::as_str)
    }

    pub fn workspace_root(&self, file: &Path, broker_root: &Path) -> Option<PathBuf> {
        if self.root_markers.is_empty() {
            return Some(broker_root.to_path_buf());
        }
        let start = if file.is_dir() {
            file
        } else {
            file.parent().unwrap_or(broker_root)
        };
        let simp_broker = simplified(broker_root);
        let mut ancestors = Vec::new();
        let mut dir = start;
        loop {
            ancestors.push(dir);
            let simp_dir = simplified(dir);
            if simp_dir == simp_broker || !simp_dir.starts_with(simp_broker) {
                break;
            }
            let Some(parent) = dir.parent() else {
                break;
            };
            dir = parent;
        }

        let has_workspace_markers = self
            .root_markers
            .iter()
            .any(|m| m == "Cargo.toml" || is_workspace_marker(m));
        if has_workspace_markers {
            for &ancestor in &ancestors {
                let base = simplified(ancestor);
                if self.root_markers.iter().any(|m| {
                    if m == "Cargo.toml" {
                        is_cargo_workspace(&base.join(m))
                    } else {
                        is_workspace_marker(m) && base.join(m).exists()
                    }
                }) {
                    return Some(ancestor.to_path_buf());
                }
            }
        }

        for &ancestor in &ancestors {
            let base = simplified(ancestor);
            if self.root_markers.iter().any(|m| base.join(m).exists()) {
                return Some(ancestor.to_path_buf());
            }
        }

        (!self.require_marker).then(|| broker_root.to_path_buf())
    }
}

fn is_workspace_marker(marker: &str) -> bool {
    matches!(
        marker,
        "go.work"
            | "pnpm-workspace.yaml"
            | "settings.gradle.kts"
            | "settings.gradle"
            | "global.json"
    )
}

fn is_cargo_workspace(cargo_toml: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(cargo_toml) else {
        return false;
    };
    contents.trim_start_matches('\u{feff}').lines().any(|line| {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        trimmed == "[workspace]" || (trimmed.starts_with("[workspace.") && trimmed.ends_with(']'))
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

const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum CachedBinary {
    Found(PathBuf, &'static str),
    Missing {
        message: String,
        expires_at: Instant,
    },
}

type CacheMap = HashMap<(String, PathBuf), CachedBinary>;

pub enum DiscoveryOutcome {
    Found(PathBuf, &'static str),
    NotFound(String),
    Indeterminate(Error),
}

pub struct Registry {
    root: Option<PathBuf>,
    env: Env,
    allow_project_bins: bool,
    trusted_projects: BTreeSet<PathBuf>,
    extra_paths: Vec<PathBuf>,
    servers: BTreeMap<String, ServerSpec>,
    cache: Mutex<CacheMap>,
}

impl Registry {
    pub fn load(root: &Path) -> Result<Self> {
        Self::load_with_env(root, Env::system())
    }

    pub fn load_user_only(env: Env) -> Result<Self> {
        let mut reg = Self {
            root: None,
            env,
            allow_project_bins: false,
            trusted_projects: BTreeSet::new(),
            extra_paths: vec![],
            servers: builtin_catalog(),
            cache: Mutex::new(HashMap::new()),
        };
        if let Some(path) = reg.env.user_config.clone()
            && path.is_file()
        {
            reg.apply_config_file(&path, true)?;
        }
        Ok(reg)
    }

    pub fn load_with_env(root: &Path, env: Env) -> Result<Self> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut reg = Self {
            root: Some(root),
            env,
            allow_project_bins: false,
            trusted_projects: BTreeSet::new(),
            extra_paths: vec![],
            servers: builtin_catalog(),
            cache: Mutex::new(HashMap::new()),
        };
        if let Some(path) = reg.env.user_config.clone()
            && path.is_file()
        {
            reg.apply_config_file(&path, true)?;
        }
        if let Some(ref project_root) = reg.root {
            let project_config = simplified(project_root).join(".structured-tools.json");
            if project_config.is_file() {
                let trusted = reg.is_project_trusted();
                reg.apply_config_file(&project_config, trusted)?;
            }
        }
        Ok(reg)
    }

    fn require_root(&self) -> &Path {
        self.root
            .as_deref()
            .expect("project-scoped registry operation requires a project root")
    }

    pub fn server_specs(&self) -> &BTreeMap<String, ServerSpec> {
        &self.servers
    }

    pub fn server_spec(&self, name: &str) -> Option<&ServerSpec> {
        self.servers.get(name)
    }

    pub fn extra_paths(&self) -> &[PathBuf] {
        &self.extra_paths
    }

    fn is_project_trusted(&self) -> bool {
        let Some(ref root) = self.root else {
            return false;
        };
        let root_uri = file_uri(root).ok();
        self.trusted_projects
            .iter()
            .any(|p| p == root || (root_uri.is_some() && file_uri(p).ok() == root_uri))
    }

    fn apply_config_file(&mut self, path: &Path, trusted: bool) -> Result<()> {
        let text = fs::read_to_string(path)
            .map_err(|e| Error::from(e).context(format!("reading {}", path.display())))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| Error::from(e).context(format!("parsing {}", path.display())))?;
        let obj = value
            .as_object()
            .ok_or_else(|| format!("{}: expected JSON object", path.display()))?;
        let base_dir = path
            .parent()
            .or_else(|| self.root.as_deref().map(simplified))
            .unwrap_or_else(|| Path::new(""));
        let root_display = self
            .root
            .as_deref()
            .map(|r| simplified(r).display().to_string())
            .unwrap_or_else(|| "<project>".to_owned());

        if let Some(tp) = obj.get("trusted_projects") {
            ensure!(
                trusted,
                "{}: only user configuration may set trusted_projects",
                path.display()
            );
            for raw in string_list(tp, &format!("{}: trusted_projects", path.display()))? {
                if let Ok(canon) = Path::new(&raw).canonicalize() {
                    self.trusted_projects.insert(canon);
                } else {
                    self.trusted_projects.insert(PathBuf::from(raw));
                }
            }
        }

        if let Some(allow) = obj.get("allow_project_bins") {
            let val = allow
                .as_bool()
                .ok_or_else(|| format!("{}: allow_project_bins must be boolean", path.display()))?;
            if val && !trusted {
                return Err(format!(
                    "{}: untrusted project cannot enable allow_project_bins; add {} to trusted_projects in user config",
                    path.display(),
                    root_display
                )
                .into());
            }
            if trusted || !val {
                self.allow_project_bins = val;
            }
        }

        if let Some(extra) = obj.get("extra_paths") {
            ensure!(
                trusted,
                "{}: untrusted project cannot configure extra_paths; add {} to trusted_projects in user config",
                path.display(),
                root_display
            );
            for raw in string_list(extra, &format!("{}: extra_paths", path.display()))? {
                let dir = PathBuf::from(raw);
                let joined = if dir.is_absolute() {
                    dir
                } else {
                    simplified(base_dir).join(dir)
                };
                self.extra_paths.push(normalize_abs(&joined)?);
            }
        }

        if let Some(servers) = obj.get("servers") {
            let map = servers
                .as_object()
                .ok_or_else(|| format!("{}: servers must be an object", path.display()))?;
            for (raw_name, cfg) in map {
                let name = self.canonical_name(raw_name).unwrap_or(raw_name).to_owned();
                self.merge_server(&name, cfg, path, trusted)?;
            }
        }
        Ok(())
    }

    fn merge_server(
        &mut self,
        name: &str,
        cfg: &Value,
        source_path: &Path,
        trusted: bool,
    ) -> Result<()> {
        let obj = cfg.as_object().ok_or_else(|| {
            format!(
                "{}: server {name:?} must be an object",
                source_path.display()
            )
        })?;
        let mut spec = self.servers.remove(name).unwrap_or_else(|| ServerSpec {
            name: name.to_owned(),
            command: vec![],
            languages: BTreeMap::new(),
            root_markers: vec![],
            require_marker: false,
            role: Role::Primary,
            priority: 110,
            initialization_options: None,
            enabled: true,
            vscode_extensions: &[],
            aliases: &[],
        });

        if let Some(enabled) = obj.get("enabled") {
            spec.enabled = enabled.as_bool().ok_or_else(|| {
                format!("{}: {name}.enabled must be boolean", source_path.display())
            })?;
        }
        let root_display = self
            .root
            .as_deref()
            .map(|r| simplified(r).display().to_string())
            .unwrap_or_else(|| "<project>".to_owned());
        if let Some(cmd) = obj.get("command") {
            ensure!(
                trusted,
                "{}: untrusted project cannot configure command for {name:?}; add {} to trusted_projects in user config",
                source_path.display(),
                root_display
            );
            let parsed = string_list(cmd, &format!("{}: {name}.command", source_path.display()))?;
            ensure!(
                !parsed.is_empty(),
                "{}: {name}.command must be a nonempty string array",
                source_path.display()
            );
            spec.command = parsed;
        }
        if let Some(langs) = obj.get("languages") {
            let map = langs.as_object().ok_or_else(|| {
                format!(
                    "{}: {name}.languages must be an object",
                    source_path.display()
                )
            })?;
            let mut parsed = BTreeMap::new();
            for (k, v) in map {
                let id = v.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                    format!(
                        "{}: {name}.languages.{k} must be a nonempty string",
                        source_path.display()
                    )
                })?;
                parsed.insert(
                    k.trim_start_matches('.').to_ascii_lowercase(),
                    id.to_owned(),
                );
            }
            spec.languages = parsed;
        }
        if let Some(exts) = obj.get("extensions") {
            let default_lang = obj
                .get("language_id")
                .map(|v| {
                    v.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                        format!(
                            "{}: {name}.language_id must be nonempty string",
                            source_path.display()
                        )
                    })
                })
                .transpose()?;
            for item in string_list(
                exts,
                &format!("{}: {name}.extensions", source_path.display()),
            )? {
                let raw = item.trim_start_matches('.').to_ascii_lowercase();
                ensure!(
                    !raw.is_empty(),
                    "{}: {name}.extensions entries must be nonempty strings",
                    source_path.display()
                );
                spec.languages
                    .insert(raw.clone(), default_lang.unwrap_or(&raw).to_owned());
            }
        }
        if let Some(markers) = obj.get("root_markers") {
            spec.root_markers = string_list(
                markers,
                &format!("{}: {name}.root_markers", source_path.display()),
            )?;
        }
        if let Some(req) = obj.get("require_marker") {
            spec.require_marker = req.as_bool().ok_or_else(|| {
                format!(
                    "{}: {name}.require_marker must be boolean",
                    source_path.display()
                )
            })?;
        }
        ensure!(
            !spec.require_marker || !spec.root_markers.is_empty(),
            "{}: {name}.require_marker requires non-empty root_markers",
            source_path.display()
        );
        if let Some(role) = obj.get("role") {
            spec.role = match role.as_str() {
                Some("primary") => Role::Primary,
                Some("auxiliary") => Role::Auxiliary,
                _ => {
                    return Err(format!(
                        "{}: {name}.role must be \"primary\" or \"auxiliary\"",
                        source_path.display()
                    )
                    .into());
                }
            };
        }
        if let Some(prio) = obj.get("priority") {
            spec.priority = prio
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| {
                    format!(
                        "{}: {name}.priority must be an integer",
                        source_path.display()
                    )
                })?;
        }
        if let Some(opts) = obj.get("initialization_options") {
            ensure!(
                trusted,
                "{}: untrusted project cannot configure initialization_options for {name:?}; add {} to trusted_projects in user config",
                source_path.display(),
                root_display
            );
            spec.initialization_options = if opts.is_null() {
                None
            } else {
                Some(opts.clone())
            };
        }
        if spec.enabled {
            ensure!(
                !spec.command.is_empty(),
                "{}: server {name:?} must specify a command",
                source_path.display()
            );
        }
        self.servers.insert(name.to_owned(), spec);
        Ok(())
    }

    pub fn canonical_name<'a>(&'a self, name: &str) -> Option<&'a str> {
        if self.servers.contains_key(name) {
            return Some(self.servers.get_key_value(name)?.0.as_str());
        }
        self.servers
            .values()
            .find(|s| s.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
            .map(|s| s.name.as_str())
    }

    pub fn spec_by_executable(&self, executable: &Path) -> Option<&ServerSpec> {
        let stem = exe_stem(executable)?.to_ascii_lowercase();
        let full = executable
            .file_name()
            .and_then(|s| s.to_str())?
            .to_ascii_lowercase();
        self.servers.values().find(|s| {
            s.enabled
                && s.command.first().is_some_and(|c| {
                    let c_low = exe_stem(Path::new(c)).unwrap_or(c).to_ascii_lowercase();
                    c_low == stem || c_low == full || s.name.eq_ignore_ascii_case(&stem)
                })
        })
    }

    pub fn servers_for_file(&self, file: &Path, requested: Option<&str>) -> Result<FileServers> {
        let broker_root = self.require_root();
        if let Some(raw) = requested {
            let key = self.canonical_name(raw).ok_or_else(|| {
                let suggestions = self.configured_names_for_file(file);
                if suggestions.is_empty() {
                    format!("unknown language server {raw:?}; check status for available servers")
                } else {
                    format!(
                        "unknown language server {raw:?}; configured for this file: {}",
                        suggestions.join(", ")
                    )
                }
            })?;
            let spec = &self.servers[key];
            ensure!(spec.enabled, "language server {key:?} is disabled");
            let language_id = spec
                .language_id_for(file)
                .map(str::to_owned)
                .unwrap_or_else(|| self.fallback_language_id(file));
            let workspace_root = spec.workspace_root(file, broker_root).ok_or_else(|| {
                format!(
                    "server {key:?} requires a root marker for {}",
                    simplified(file).display()
                )
            })?;
            let resolved = self.resolve_spec(spec, language_id, workspace_root)?;
            return Ok(FileServers {
                primary: resolved,
                auxiliaries: vec![],
            });
        }

        let mut matching = vec![];
        for spec in self.servers.values() {
            if !spec.enabled {
                continue;
            }
            let Some(language_id) = spec.language_id_for(file) else {
                continue;
            };
            let Some(workspace_root) = spec.workspace_root(file, broker_root) else {
                continue;
            };
            matching.push((spec, language_id.to_owned(), workspace_root));
        }

        if matching.is_empty() {
            let label = match file.extension().and_then(|s| s.to_str()) {
                Some(ext) if !ext.is_empty() => format!(".{ext}"),
                _ => file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file")
                    .to_owned(),
            };
            return Err(format!(
                "no language server configured for {label}; add one in user config or connect an editor via `structured-tools lsp`"
            )
            .into());
        }

        let mut resolved = vec![];
        let mut tried = vec![];
        for (spec, language_id, workspace_root) in matching {
            match self.resolve_spec(spec, language_id, workspace_root) {
                Ok(server) => resolved.push(server),
                Err(err) => {
                    if self.has_env_override(spec) {
                        return Err(err);
                    }
                    tried.push(spec.name.as_str());
                }
            }
        }

        if resolved.is_empty() {
            return Err(format!(
                "cannot find a language server for {} (tried: {}). Install one on PATH, configure it, or set STRUCTURED_TOOLS_<SERVER>",
                file.file_name().unwrap_or_default().to_string_lossy(),
                tried.join(", ")
            )
            .into());
        }

        resolved.sort_by(|a, b| {
            (a.role == Role::Auxiliary)
                .cmp(&(b.role == Role::Auxiliary))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.name.cmp(&b.name))
        });

        let primary = resolved.remove(0);
        let auxiliaries = resolved
            .into_iter()
            .filter(|s| s.role == Role::Auxiliary)
            .collect();
        Ok(FileServers {
            primary,
            auxiliaries,
        })
    }

    pub fn resolve_by_name(&self, name: &str, dir: Option<&Path>) -> Result<ResolvedServer> {
        let broker_root = self.require_root();
        let key = self
            .canonical_name(name)
            .ok_or_else(|| format!("unknown language server {name:?}"))?;
        let spec = &self.servers[key];
        ensure!(spec.enabled, "language server {key:?} is disabled");
        let target_dir = dir.unwrap_or(broker_root);
        let workspace_root = spec
            .workspace_root(target_dir, broker_root)
            .unwrap_or_else(|| broker_root.to_path_buf());
        self.resolve_spec(spec, String::new(), workspace_root)
    }

    fn configured_names_for_file(&self, file: &Path) -> Vec<&str> {
        self.servers
            .values()
            .filter(|s| s.enabled && s.language_id_for(file).is_some())
            .map(|s| s.name.as_str())
            .collect()
    }

    pub fn available(&self) -> Vec<Value> {
        let broker_root = self.require_root();
        let mut out = vec![];
        for spec in self.servers.values() {
            if !spec.enabled || spec.command.is_empty() {
                continue;
            }
            if let Ok((exe, source)) = self.find_binary(spec, broker_root) {
                let extensions: Vec<&str> = spec.languages.keys().map(String::as_str).collect();
                out.push(json!({
                    "name": spec.name,
                    "role": spec.role.as_str(),
                    "priority": spec.priority,
                    "source": source,
                    "executable": simplified(&exe),
                    "extensions": extensions,
                }));
            }
        }
        out
    }

    pub fn fallback_language_id(&self, path: &Path) -> String {
        for spec in self.servers.values() {
            if let Some(id) = spec.language_id_for(path) {
                return id.to_owned();
            }
        }
        path.extension()
            .or_else(|| path.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("plaintext")
            .to_ascii_lowercase()
    }

    fn has_env_override(&self, spec: &ServerSpec) -> bool {
        self.env.overrides.contains_key(&env_var_name(&spec.name))
            || spec
                .command
                .first()
                .is_some_and(|c| self.env.overrides.contains_key(&env_var_name(c)))
    }

    fn resolve_spec(
        &self,
        spec: &ServerSpec,
        language_id: String,
        workspace_root: PathBuf,
    ) -> Result<ResolvedServer> {
        let (exe, _) = self.find_binary(spec, &workspace_root)?;
        let mut command = Vec::with_capacity(spec.command.len());
        command.push(exe.into_os_string());
        command.extend(spec.command[1..].iter().map(OsString::from));
        Ok(ResolvedServer {
            name: spec.name.clone(),
            language_id,
            role: spec.role,
            priority: spec.priority,
            command,
            workspace_root,
            initialization_options: spec.initialization_options.clone(),
        })
    }

    #[allow(dead_code)]
    pub fn clear_cache(&self) {
        self.cache.lock().unwrap().clear();
    }

    fn is_project_local(&self, candidate: &Path) -> bool {
        let Some(ref root) = self.root else {
            return false;
        };
        let simp_root = simplified(root);
        simplified(candidate).starts_with(simp_root)
            || candidate.canonicalize().is_ok_and(|c| c.starts_with(root))
    }

    fn find_binary(
        &self,
        spec: &ServerSpec,
        workspace_root: &Path,
    ) -> Result<(PathBuf, &'static str)> {
        let key = (spec.name.clone(), workspace_root.to_path_buf());
        let cached = self.cache.lock().unwrap().get(&key).cloned();
        match cached {
            Some(CachedBinary::Found(path, source)) => {
                if is_executable_file(&path)
                    && !is_forbidden_shim_target(&path, self.env.shim_dir.as_deref())
                {
                    return Ok((path, source));
                }
                self.cache.lock().unwrap().remove(&key);
            }
            Some(CachedBinary::Missing {
                message,
                expires_at,
            }) => {
                if Instant::now() < expires_at {
                    return Err(message.into());
                }
                self.cache.lock().unwrap().remove(&key);
            }
            None => {}
        }
        match self.find_binary_uncached(spec, workspace_root) {
            Ok(res) => {
                self.cache
                    .lock()
                    .unwrap()
                    .insert(key, CachedBinary::Found(res.0.clone(), res.1));
                Ok(res)
            }
            Err(err) => {
                self.cache.lock().unwrap().insert(
                    key,
                    CachedBinary::Missing {
                        message: err.to_string(),
                        expires_at: Instant::now() + NEGATIVE_CACHE_TTL,
                    },
                );
                Err(err)
            }
        }
    }

    fn find_binary_uncached(
        &self,
        spec: &ServerSpec,
        workspace_root: &Path,
    ) -> Result<(PathBuf, &'static str)> {
        let program = spec
            .command
            .first()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("server {:?} has an empty command", spec.name))?;
        let override_keys = [spec.name.as_str(), program.as_str()];
        match self.search_candidate(
            program,
            &override_keys,
            spec.vscode_extensions,
            Some(workspace_root),
            true,
            false,
        ) {
            DiscoveryOutcome::Found(path, source) => Ok((path, source)),
            DiscoveryOutcome::NotFound(msg) => Err(msg.into()),
            DiscoveryOutcome::Indeterminate(err) => Err(err),
        }
    }

    /// Discover a server's underlying executable for `structured-tools shim sync` / `status`.
    /// Distinguishes confirmed absence from indeterminate config/filesystem errors and never
    /// creates a global shim solely because a repo-local bin dir appeared on PATH.
    pub fn discover_server_for_sync(&self, spec: &ServerSpec) -> DiscoveryOutcome {
        let Some(program) = spec.command.first().filter(|s| !s.is_empty()) else {
            return DiscoveryOutcome::NotFound(format!(
                "server {:?} has an empty command",
                spec.name
            ));
        };
        let override_keys = [spec.name.as_str(), program.as_str()];
        self.search_candidate(
            program,
            &override_keys,
            spec.vscode_extensions,
            None,
            false,
            true,
        )
    }

    /// Resolve a literal bare command name for `structured-tools lsp -- <SERVER>`.
    /// Preserves arbitrary unknown executables and never silently substitutes a different
    /// executable name (e.g. `pyright` stays `pyright`, never remapped to `pyright-langserver`).
    pub fn resolve_proxy_executable(&self, key: &str, workspace_root: &Path) -> Result<PathBuf> {
        let key_stem = exe_stem(Path::new(key)).unwrap_or(key).to_ascii_lowercase();
        // Match a spec ONLY if it uses the same launcher executable (or exact server name).
        let matching_spec = self.servers.values().find(|s| {
            s.enabled
                && (s.name.eq_ignore_ascii_case(&key_stem)
                    || s.command.first().is_some_and(|c| {
                        exe_stem(Path::new(c))
                            .unwrap_or(c)
                            .eq_ignore_ascii_case(&key_stem)
                    }))
        });
        let mut override_keys = vec![key];
        let mut vscode_exts: &[&str] = &[];
        if let Some(spec) = matching_spec {
            if !override_keys.contains(&spec.name.as_str()) {
                override_keys.push(spec.name.as_str());
            }
            vscode_exts = spec.vscode_extensions;
            // If trusted config explicitly pointed this server's command[0] at a path for the
            // same executable name, honor it; never silently swap to an unrelated executable.
            if let Some(configured) = spec.command.first()
                && Path::new(configured).components().count() > 1
                && exe_stem(Path::new(configured))
                    .unwrap_or(configured)
                    .eq_ignore_ascii_case(&key_stem)
            {
                return self.resolve_explicit_path(Path::new(configured));
            }
        }
        match self.search_candidate(
            key,
            &override_keys,
            vscode_exts,
            Some(workspace_root),
            true,
            false,
        ) {
            DiscoveryOutcome::Found(path, _) => Ok(path),
            DiscoveryOutcome::NotFound(msg) => Err(msg.into()),
            DiscoveryOutcome::Indeterminate(err) => Err(err),
        }
    }

    /// Resolve the underlying executable for a managed shim during mux dispatch.
    /// Uses the manifest's canonical server identity and rejects incompatible trusted-project
    /// launcher substitutions (such as `["node", "server.js", "--stdio"]`) instead of running
    /// the wrong executable with the editor's original arguments.
    pub fn resolve_shim_executable(
        &self,
        server_name: &str,
        launcher: &str,
        workspace_root: &Path,
    ) -> Result<PathBuf> {
        let launcher_stem = exe_stem(Path::new(launcher))
            .unwrap_or(launcher)
            .to_ascii_lowercase();
        let spec = self.servers.get(server_name);
        let mut override_keys = vec![launcher];
        let mut vscode_exts: &[&str] = &[];
        if let Some(spec) = spec {
            if !override_keys.contains(&spec.name.as_str()) {
                override_keys.push(spec.name.as_str());
            }
            vscode_exts = spec.vscode_extensions;
            if spec.enabled
                && let Some(configured) = spec.command.first()
            {
                let cfg_stem = exe_stem(Path::new(configured))
                    .unwrap_or(configured)
                    .to_ascii_lowercase();
                if cfg_stem != launcher_stem {
                    return Err(format!(
                        "server {server_name:?} is configured with launcher {configured:?}, which is incompatible with shim {launcher:?}; configure the editor directly with `structured-tools lsp -- ...` or update the server command"
                    )
                    .into());
                }
                if Path::new(configured).components().count() > 1 {
                    return self.resolve_explicit_path(Path::new(configured));
                }
            }
        }
        match self.search_candidate(
            launcher,
            &override_keys,
            vscode_exts,
            Some(workspace_root),
            true,
            false,
        ) {
            DiscoveryOutcome::Found(path, _) => Ok(path),
            DiscoveryOutcome::NotFound(msg) => Err(msg.into()),
            DiscoveryOutcome::Indeterminate(err) => Err(err),
        }
    }

    /// Resolve a managed shim's real launcher for non-LSP passthrough (user-only, no project config).
    pub fn resolve_passthrough_executable(
        &self,
        server_name: Option<&str>,
        launcher: &str,
    ) -> Result<PathBuf> {
        let mut override_keys = vec![launcher];
        let mut vscode_exts: &[&str] = &[];
        if let Some(name) = server_name
            && let Some(spec) = self.servers.get(name)
        {
            if !override_keys.contains(&spec.name.as_str()) {
                override_keys.push(spec.name.as_str());
            }
            vscode_exts = spec.vscode_extensions;
        }
        match self.search_candidate(launcher, &override_keys, vscode_exts, None, false, false) {
            DiscoveryOutcome::Found(path, _) => Ok(path),
            DiscoveryOutcome::NotFound(msg) => Err(msg.into()),
            DiscoveryOutcome::Indeterminate(err) => Err(err),
        }
    }

    fn resolve_explicit_path(&self, raw_path: &Path) -> Result<PathBuf> {
        let base = self
            .root
            .as_deref()
            .or_else(|| self.env.user_config.as_deref().and_then(Path::parent))
            .unwrap_or_else(|| Path::new(""));
        let resolved = resolve_command_path(base, raw_path)?;
        ensure!(
            !is_forbidden_shim_target(&resolved, self.env.shim_dir.as_deref()),
            "configured executable {} points to a structured-tools shim; point to the real executable instead",
            resolved.display()
        );
        Ok(resolved)
    }

    fn search_candidate(
        &self,
        program: &str,
        override_keys: &[&str],
        vscode_extensions: &[&str],
        workspace_root: Option<&Path>,
        allow_project_scope: bool,
        exclude_repo_local_path: bool,
    ) -> DiscoveryOutcome {
        let shim_dir = self.env.shim_dir.as_deref();

        // 1. Explicit env override by server name or binary name.
        let mut checked_vars = Vec::new();
        for &key in override_keys {
            let var = env_var_name(key);
            if checked_vars.contains(&var) {
                continue;
            }
            checked_vars.push(var.clone());
            if let Some(raw) = self.env.overrides.get(&var) {
                let path = PathBuf::from(raw);
                if !path.is_absolute() {
                    return DiscoveryOutcome::Indeterminate(
                        format!("{var} must be an absolute executable path").into(),
                    );
                }
                let norm = match normalize_abs(&path) {
                    Ok(n) => n,
                    Err(e) => return DiscoveryOutcome::Indeterminate(e),
                };
                if !is_executable_file(&norm) {
                    return DiscoveryOutcome::Indeterminate(
                        format!("{var} must be an absolute executable path").into(),
                    );
                }
                if is_forbidden_shim_target(&norm, shim_dir) {
                    return DiscoveryOutcome::Indeterminate(
                        format!(
                            "{var} points to a structured-tools shim ({}); point to the real executable instead",
                            norm.display()
                        )
                        .into(),
                    );
                }
                return DiscoveryOutcome::Found(norm, "env");
            }
        }

        // 2. Explicit path with directory components in program.
        let raw_path = Path::new(program);
        if raw_path.components().count() > 1 {
            return match self.resolve_explicit_path(raw_path) {
                Ok(p) => DiscoveryOutcome::Found(p, "config"),
                Err(e) => DiscoveryOutcome::NotFound(e.to_string()),
            };
        }

        let mut io_error: Option<Error> = None;
        let not_shim = |candidate: &Path| !is_forbidden_shim_target(candidate, shim_dir);

        // 3. Trusted extra_paths.
        for dir in &self.extra_paths {
            match resolve_in_dir_checked(dir, program) {
                Ok(Some(file)) if not_shim(&file) => match normalize_abs(&file) {
                    Ok(norm) => return DiscoveryOutcome::Found(norm, "config"),
                    Err(e) => return DiscoveryOutcome::Indeterminate(e),
                },
                Ok(_) => {}
                Err(e) if io_error.is_none() => {
                    io_error = Some(Error::from(e).context(format!("probing {}", dir.display())));
                }
                Err(_) => {}
            }
        }

        // 4. Repo-local bins (ONLY when opted in by user config or trusted project).
        if allow_project_scope
            && self.allow_project_bins
            && let (Some(ws), Some(broker_root)) = (workspace_root, self.root.as_deref())
        {
            for dir in project_bin_dirs(ws, broker_root) {
                match resolve_in_dir_checked(&dir, program) {
                    Ok(Some(file)) if not_shim(&file) => match normalize_abs(&file) {
                        Ok(norm) => return DiscoveryOutcome::Found(norm, "project_bin"),
                        Err(e) => return DiscoveryOutcome::Indeterminate(e),
                    },
                    Ok(_) => {}
                    Err(e) if io_error.is_none() => {
                        io_error =
                            Some(Error::from(e).context(format!("probing {}", dir.display())));
                    }
                    Err(_) => {}
                }
            }
        }

        // 5. System PATH (absolute entries only, skipping shim_dir and project-local bins unless allowed).
        let allow_path = |candidate: &Path| {
            if !not_shim(candidate) {
                return false;
            }
            if allow_project_scope && !self.allow_project_bins && self.is_project_local(candidate) {
                return false;
            }
            if exclude_repo_local_path && candidate.parent().is_some_and(is_repo_local_bin_dir) {
                return false;
            }
            true
        };
        match find_on_path_checked(program, self.env.path.as_deref(), &allow_path) {
            Ok(Some(file)) => match normalize_abs(&file) {
                Ok(norm) => return DiscoveryOutcome::Found(norm, "path"),
                Err(e) => return DiscoveryOutcome::Indeterminate(e),
            },
            Ok(None) => {}
            Err(e) if io_error.is_none() => io_error = Some(e),
            Err(_) => {}
        }

        // 6. Common user-level tool directories & matching IDE extensions.
        let allow_tool = |candidate: &Path| {
            not_shim(candidate)
                && (!allow_project_scope
                    || self.allow_project_bins
                    || !self.is_project_local(candidate))
        };
        if self.env.scan_tool_dirs {
            match find_in_tool_dirs_checked(program, vscode_extensions, &self.env, &allow_tool) {
                Ok(Some((file, source))) => match normalize_abs(&file) {
                    Ok(norm) => return DiscoveryOutcome::Found(norm, source),
                    Err(e) => return DiscoveryOutcome::Indeterminate(e),
                },
                Ok(None) => {}
                Err(e) if io_error.is_none() => io_error = Some(e),
                Err(_) => {}
            }
        }

        if let Some(err) = io_error {
            return DiscoveryOutcome::Indeterminate(err);
        }

        let var = checked_vars
            .first()
            .cloned()
            .unwrap_or_else(|| env_var_name(program));
        DiscoveryOutcome::NotFound(format!(
            "cannot find {program} on PATH. Install it or set {var} to its absolute path"
        ))
    }
}

pub fn normalize_abs(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut out = PathBuf::new();
    for comp in simplified(&abs).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// Strip recognized Windows executable suffixes (`.exe`, `.cmd`, `.bat`) without
/// truncating dotted executable names like `foo.bar`.
pub fn exe_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    #[cfg(windows)]
    {
        for ext in [".exe", ".cmd", ".bat"] {
            if name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext) {
                return Some(&name[..name.len() - ext.len()]);
            }
        }
    }
    Some(name)
}

/// Returns true if `candidate` resides inside `shim_dir` (checking both normalized
/// and canonical parent directories to handle symlinks and Windows junctions).
pub fn is_in_shim_dir(candidate: &Path, shim_dir: Option<&Path>) -> bool {
    let Some(shim_dir) = shim_dir else {
        return false;
    };
    let Some(parent) = candidate.parent() else {
        return false;
    };
    same_dir_path(parent, shim_dir)
}

/// Returns true if `candidate` canonicalizes to the running `structured-tools` executable
/// (when running as `structured-tools` or a managed shim, never blocking test harnesses).
pub fn is_self_binary(candidate: &Path, shim_dir: Option<&Path>) -> bool {
    let Ok(exe) = env::current_exe() else {
        return false;
    };
    let exe_is_structured_tools = exe_stem(&exe)
        .is_some_and(|s| s.eq_ignore_ascii_case("structured-tools"))
        || is_in_shim_dir(&exe, shim_dir);
    if !exe_is_structured_tools {
        return false;
    }
    let (Ok(cand_canon), Ok(exe_canon)) = (candidate.canonicalize(), exe.canonicalize()) else {
        return false;
    };
    #[cfg(windows)]
    {
        simplified(&cand_canon)
            .to_string_lossy()
            .eq_ignore_ascii_case(&simplified(&exe_canon).to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        cand_canon == exe_canon
    }
}

pub fn is_forbidden_shim_target(candidate: &Path, shim_dir: Option<&Path>) -> bool {
    is_in_shim_dir(candidate, shim_dir) || is_self_binary(candidate, shim_dir)
}

fn is_repo_local_bin_dir(dir: &Path) -> bool {
    let comps: Vec<String> = simplified(dir)
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if comps.len() < 2 {
        return false;
    }
    let last2 = (
        comps[comps.len() - 2].as_str(),
        comps[comps.len() - 1].as_str(),
    );
    matches!(
        last2,
        ("node_modules", ".bin")
            | (".venv", "bin")
            | (".venv", "scripts")
            | ("venv", "bin")
            | ("venv", "scripts")
    )
}

pub fn resolve_command_path(base_dir: &Path, raw: &Path) -> Result<PathBuf> {
    let candidate = if raw.is_absolute() {
        normalize_abs(raw)?
    } else {
        normalize_abs(&simplified(base_dir).join(raw))?
    };
    let parent = candidate.parent().ok_or_else(|| {
        format!(
            "configured executable has no parent: {}",
            candidate.display()
        )
    })?;
    let name = candidate
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid executable name: {}", candidate.display()))?;
    let resolved = resolve_in_dir(parent, name)
        .ok_or_else(|| format!("configured executable not found: {}", candidate.display()))?;
    normalize_abs(&resolved)
}

/// Resolve a bare command name using the user-level registry (used when no project context exists).
#[allow(dead_code)]
pub fn find_executable(key: &str) -> Result<PathBuf> {
    let reg = Registry::load_user_only(Env::system())?;
    reg.resolve_passthrough_executable(None, key)
}

pub fn env_var_name(key: &str) -> String {
    format!(
        "STRUCTURED_TOOLS_{}",
        key.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
    )
}

pub fn user_home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }
}

fn abs_env_dir(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn user_config_path() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("STRUCTURED_TOOLS_CONFIG")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = abs_env_dir("APPDATA") {
            let p = appdata.join("structured-tools").join("config.json");
            if p.is_file() {
                return Some(p);
            }
        }
        user_home().map(|h| {
            h.join(".config")
                .join("structured-tools")
                .join("config.json")
        })
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = abs_env_dir("XDG_CONFIG_HOME") {
            return Some(xdg.join("structured-tools").join("config.json"));
        }
        user_home().map(|h| {
            h.join(".config")
                .join("structured-tools")
                .join("config.json")
        })
    }
}

fn project_bin_dirs(workspace_root: &Path, broker_root: &Path) -> Vec<PathBuf> {
    let canon_broker = broker_root
        .canonicalize()
        .unwrap_or_else(|_| broker_root.to_path_buf());
    let canon_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    // Enforce containment: never search project-local bins outside the trusted broker root.
    let start = if canon_ws.starts_with(&canon_broker) {
        canon_ws
    } else {
        canon_broker.clone()
    };
    let mut dirs = vec![];
    let mut current: &Path = &start;
    loop {
        let base = simplified(current);
        dirs.push(base.join("node_modules").join(".bin"));
        #[cfg(windows)]
        {
            dirs.push(base.join(".venv").join("Scripts"));
            dirs.push(base.join("venv").join("Scripts"));
        }
        #[cfg(not(windows))]
        {
            dirs.push(base.join(".venv").join("bin"));
            dirs.push(base.join("venv").join("bin"));
        }
        if current == canon_broker || !current.starts_with(&canon_broker) {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    dirs
}

fn find_on_path_checked<F: Fn(&Path) -> bool>(
    key: &str,
    path: Option<&std::ffi::OsStr>,
    accept: &F,
) -> Result<Option<PathBuf>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let mut first_err: Option<Error> = None;
    for dir in env::split_paths(path).filter(|dir| dir.is_absolute()) {
        match resolve_in_dir_checked(&dir, key) {
            Ok(Some(file)) if accept(&file) => return Ok(Some(file)),
            Ok(_) => {}
            Err(e) if first_err.is_none() => {
                first_err = Some(Error::from(e).context(format!("probing {}", dir.display())));
            }
            Err(_) => {}
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(None)
}

fn find_in_tool_dirs_checked<F: Fn(&Path) -> bool>(
    key: &str,
    vscode_extensions: &[&str],
    env: &Env,
    accept: &F,
) -> Result<Option<(PathBuf, &'static str)>> {
    let mut first_err: Option<Error> = None;
    for dir in &env.tool_dirs {
        match resolve_in_dir_checked(dir, key) {
            Ok(Some(file)) if accept(&file) => return Ok(Some((file, "tool_dir"))),
            Ok(_) => {}
            Err(e) if first_err.is_none() => {
                first_err = Some(Error::from(e).context(format!("probing {}", dir.display())));
            }
            Err(_) => {}
        }
    }
    // Only scan IDE extension folders when specific publisher.extension prefixes are known.
    if !vscode_extensions.is_empty()
        && let Some(home) = env.home.as_deref()
        && let Some(file) = find_in_extension_roots(
            &vscode_extension_roots(home),
            key,
            vscode_extensions,
            accept,
        )
    {
        return Ok(Some((file, "vscode_ext")));
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(None)
}

/// Detect candidate `mise` shim directories (respecting `MISE_SHIMS_DIR`, `MISE_DATA_DIR`,
/// and OS defaults).
pub fn mise_shims_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![];
    let mut seen = BTreeSet::new();
    let mut push = |p: PathBuf| {
        if p.is_absolute() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };
    if let Some(shims) = abs_env_dir("MISE_SHIMS_DIR") {
        push(shims);
    }
    if let Some(data) = abs_env_dir("MISE_DATA_DIR") {
        push(data.join("shims"));
    }
    #[cfg(windows)]
    {
        if let Some(local) = abs_env_dir("LOCALAPPDATA") {
            push(local.join("mise").join("shims"));
        }
        if let Some(home) = home {
            push(
                home.join("AppData")
                    .join("Local")
                    .join("mise")
                    .join("shims"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = abs_env_dir("XDG_DATA_HOME") {
            push(xdg.join("mise").join("shims"));
        }
        if let Some(home) = home {
            push(home.join(".local").join("share").join("mise").join("shims"));
        }
    }
    dirs
}

fn common_tool_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![];
    let mut seen = BTreeSet::new();
    let mut push = |p: PathBuf| {
        if p.is_absolute() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    for dir in mise_shims_dirs(home) {
        push(dir);
    }

    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        push(
            PathBuf::from(&local)
                .join("nvim-data")
                .join("mason")
                .join("bin"),
        );
        push(PathBuf::from(local).join("pnpm"));
    }
    #[cfg(not(windows))]
    if let Some(xdg) = env::var_os("XDG_DATA_HOME") {
        push(PathBuf::from(xdg).join("nvim").join("mason").join("bin"));
    }

    if let Some(cargo) = env::var_os("CARGO_HOME") {
        push(PathBuf::from(cargo).join("bin"));
    }
    if let Some(gobin) = env::var_os("GOBIN") {
        push(PathBuf::from(gobin));
    }
    if let Some(gopath) = env::var_os("GOPATH") {
        for p in env::split_paths(&gopath) {
            push(p.join("bin"));
        }
    }
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA") {
        push(PathBuf::from(appdata).join("npm"));
    }

    if let Some(home) = home {
        #[cfg(not(windows))]
        push(
            home.join(".local")
                .join("share")
                .join("nvim")
                .join("mason")
                .join("bin"),
        );
        #[cfg(windows)]
        push(
            home.join("AppData")
                .join("Local")
                .join("nvim-data")
                .join("mason")
                .join("bin"),
        );
        push(home.join(".cargo").join("bin"));
        push(home.join("go").join("bin"));
        push(home.join(".local").join("bin"));
        push(home.join(".bun").join("bin"));
        push(home.join(".npm-global").join("bin"));
        push(home.join(".local").join("share").join("pnpm"));
        push(home.join(".yarn").join("bin"));
    }
    dirs
}

fn vscode_extension_roots(home: &Path) -> Vec<PathBuf> {
    [
        ".vscode",
        ".vscode-insiders",
        ".cursor",
        ".vscode-oss",
        ".windsurf",
    ]
    .into_iter()
    .map(|dir| home.join(dir).join("extensions"))
    .filter(|p| p.is_dir())
    .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PreSeg {
    Num(u64),
    Text(String),
}

fn parse_pre(s: &str) -> Vec<PreSeg> {
    s.split(['.', '-', '_'])
        .filter(|seg| !seg.is_empty())
        .map(|seg| match seg.parse::<u64>() {
            Ok(n) => PreSeg::Num(n),
            Err(_) => PreSeg::Text(seg.to_owned()),
        })
        .collect()
}

/// Extract numeric version tuple, stability flag, and parsed prerelease segments.
/// Returns `None` if an explicit platform suffix does not match the host OS/arch.
fn parse_version_key(name: &str) -> Option<(Vec<u64>, bool, Vec<PreSeg>)> {
    const PLATFORMS: &[&str] = &[
        "win32-x64",
        "win32-arm64",
        "linux-x64",
        "linux-arm64",
        "darwin-x64",
        "darwin-arm64",
    ];
    let current = match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => "win32-x64",
        ("windows", "aarch64") => "win32-arm64",
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("macos", "aarch64") => "darwin-arm64",
        _ => "",
    };
    let starts = std::iter::once(0).chain(name.match_indices(['-', '_']).map(|(idx, _)| idx + 1));
    for idx in starts {
        let tail = &name[idx..];
        if !tail.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            continue;
        }
        let (ver_part, rest) = tail.split_once('-').map_or((tail, ""), |(v, r)| (v, r));
        let nums: Option<Vec<u64>> = ver_part.split('.').map(|p| p.parse::<u64>().ok()).collect();
        if let Some(nums) = nums
            && !nums.is_empty()
        {
            if rest.is_empty() {
                return Some((nums, true, vec![]));
            }
            if PLATFORMS.contains(&rest) {
                return (rest == current).then_some((nums, true, vec![]));
            }
            if let Some((pre, plat)) = PLATFORMS.iter().find_map(|plat| {
                rest.strip_suffix(&format!("-{plat}"))
                    .map(|pre| (pre, *plat))
            }) {
                return (plat == current).then_some((nums, pre.is_empty(), parse_pre(pre)));
            }
            return Some((nums, false, parse_pre(rest)));
        }
    }
    Some((vec![], false, vec![]))
}

type VersionEntry = ((Vec<u64>, bool, Vec<PreSeg>, String), PathBuf);

fn find_in_extension_roots<F: Fn(&Path) -> bool>(
    ext_roots: &[PathBuf],
    key: &str,
    prefixes: &[&str],
    accept: &F,
) -> Option<PathBuf> {
    let mut dirs: Vec<VersionEntry> = vec![];
    for ext_root in ext_roots {
        let Ok(entries) = fs::read_dir(ext_root) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let Some(matched_pre) = prefixes
                .iter()
                .map(|p| p.to_ascii_lowercase())
                .filter(|pre| lower == *pre || lower.starts_with(&format!("{pre}-")))
                .max_by_key(|pre| pre.len())
            else {
                continue;
            };
            let tail = lower[matched_pre.len()..].trim_start_matches('-');
            let Some((ver, stable, pre)) = parse_version_key(tail) else {
                continue;
            };
            dirs.push(((ver, stable, pre, lower), path));
        }
    }
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    for (_, ext_dir) in dirs {
        for sub in [
            "",
            "server",
            "server/bin",
            "bin",
            "bundled/libs/bin",
            "dist",
        ] {
            let candidate_dir = if sub.is_empty() {
                ext_dir.clone()
            } else {
                ext_dir.join(sub)
            };
            if let Some(file) = resolve_in_dir(&candidate_dir, key)
                && accept(&file)
            {
                return Some(file);
            }
        }
        if let Ok(children) = fs::read_dir(&ext_dir) {
            let mut subdirs: Vec<VersionEntry> = children
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .filter_map(|p| {
                    let name = p.file_name()?.to_str()?.to_ascii_lowercase();
                    let (ver, stable, pre) = parse_version_key(&name)?;
                    Some(((ver, stable, pre, name), p))
                })
                .collect();
            subdirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for (_, sub) in subdirs {
                if let Some(file) = resolve_in_dir(&sub.join("bin"), key)
                    && accept(&file)
                {
                    return Some(file);
                }
            }
        }
    }
    None
}

fn resolve_in_dir_checked(dir: &Path, key: &str) -> std::io::Result<Option<PathBuf>> {
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    #[cfg(windows)]
    let suffixes: &[&str] = {
        let low = key.to_ascii_lowercase();
        if low.ends_with(".exe") || low.ends_with(".cmd") || low.ends_with(".bat") {
            &[""]
        } else {
            &[".exe", ".cmd", ".bat"]
        }
    };
    #[cfg(not(windows))]
    let suffixes: &[&str] = &[""];

    for suffix in suffixes {
        let file = dir.join(format!("{key}{suffix}"));
        match fs::metadata(&file) {
            Ok(_) if is_executable_file(&file) => return Ok(Some(file)),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

pub(crate) fn resolve_in_dir(dir: &Path, key: &str) -> Option<PathBuf> {
    resolve_in_dir_checked(dir, key).ok().flatten()
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        ext.eq_ignore_ascii_case("exe")
            || ext.eq_ignore_ascii_case("cmd")
            || ext.eq_ignore_ascii_case("bat")
    }
}

fn string_list(val: &Value, label: &str) -> Result<Vec<String>> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{label} must be an array"))?;
    arr.iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| Error::from(format!("{label} entries must be nonempty strings")))
        })
        .collect()
}

struct Builtin {
    name: &'static str,
    command: &'static [&'static str],
    languages: &'static [(&'static str, &'static str)],
    markers: &'static [&'static str],
    require_marker: bool,
    role: Role,
    priority: i32,
    vscode: &'static [&'static str],
    aliases: &'static [&'static str],
}

#[allow(clippy::too_many_arguments)]
const fn b(
    name: &'static str,
    command: &'static [&'static str],
    languages: &'static [(&'static str, &'static str)],
    markers: &'static [&'static str],
    require_marker: bool,
    role: Role,
    priority: i32,
    vscode: &'static [&'static str],
    aliases: &'static [&'static str],
) -> Builtin {
    Builtin {
        name,
        command,
        languages,
        markers,
        require_marker,
        role,
        priority,
        vscode,
        aliases,
    }
}

const JS_TS: &[(&str, &str)] = &[
    ("ts", "typescript"),
    ("cts", "typescript"),
    ("mts", "typescript"),
    ("tsx", "typescriptreact"),
    ("js", "javascript"),
    ("cjs", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascriptreact"),
];
const PYTHON: &[(&str, &str)] = &[("py", "python"), ("pyi", "python")];
const C_CPP: &[(&str, &str)] = &[
    ("c", "c"),
    ("cc", "cpp"),
    ("cpp", "cpp"),
    ("cxx", "cpp"),
    ("h", "cpp"),
    ("hh", "cpp"),
    ("hpp", "cpp"),
    ("hxx", "cpp"),
];
const BIOME_LANGS: &[(&str, &str)] = &[
    ("ts", "typescript"),
    ("cts", "typescript"),
    ("mts", "typescript"),
    ("tsx", "typescriptreact"),
    ("js", "javascript"),
    ("cjs", "javascript"),
    ("mjs", "javascript"),
    ("jsx", "javascriptreact"),
    ("json", "json"),
    ("jsonc", "jsonc"),
    ("css", "css"),
];

#[rustfmt::skip]
const BUILTINS: &[Builtin] = &[
    b("rust-analyzer", &["rust-analyzer"], &[("rs", "rust")], &["Cargo.toml"], false, Role::Primary, 100, &["rust-lang.rust-analyzer"], &[]),
    b("gopls", &["gopls"], &[("go", "go")], &["go.work", "go.mod"], false, Role::Primary, 100, &["golang.go"], &[]),
    b("basedpyright-langserver", &["basedpyright-langserver", "--stdio"], PYTHON, &["pyproject.toml", "pyrightconfig.json", "setup.py", "requirements.txt"], false, Role::Primary, 100, &["detachhead.basedpyright"], &["basedpyright"]),
    b("pyright-langserver", &["pyright-langserver", "--stdio"], PYTHON, &["pyrightconfig.json", "pyproject.toml", "setup.py", "requirements.txt"], false, Role::Primary, 90, &["ms-pyright.pyright"], &["pyright"]),
    b("ty", &["ty", "server"], PYTHON, &["ty.toml", "pyproject.toml"], false, Role::Primary, 85, &["astral-sh.ty"], &[]),
    b("pylsp", &["pylsp"], PYTHON, &["pyproject.toml", "setup.py"], false, Role::Primary, 70, &[], &[]),
    b("jedi-language-server", &["jedi-language-server"], PYTHON, &["pyproject.toml", "setup.py"], false, Role::Primary, 60, &[], &[]),
    b("ruff", &["ruff", "server"], PYTHON, &["ruff.toml", ".ruff.toml", "pyproject.toml"], false, Role::Auxiliary, 50, &["charliermarsh.ruff"], &[]),
    b("vtsls", &["vtsls", "--stdio"], JS_TS, &["pnpm-workspace.yaml", "tsconfig.json", "jsconfig.json", "package.json"], false, Role::Primary, 100, &[], &[]),
    b("typescript-language-server", &["typescript-language-server", "--stdio"], JS_TS, &["pnpm-workspace.yaml", "tsconfig.json", "jsconfig.json", "package.json"], false, Role::Primary, 90, &[], &["tsserver"]),
    b("biome", &["biome", "lsp-proxy"], BIOME_LANGS, &["biome.json", "biome.jsonc"], true, Role::Auxiliary, 50, &["biomejs.biome"], &[]),
    b("vscode-eslint-language-server", &["vscode-eslint-language-server", "--stdio"], JS_TS, &["eslint.config.js", "eslint.config.mjs", "eslint.config.cjs", "eslint.config.ts", ".eslintrc", ".eslintrc.js", ".eslintrc.cjs", ".eslintrc.json", ".eslintrc.yml", ".eslintrc.yaml"], true, Role::Auxiliary, 40, &["dbaeumer.vscode-eslint"], &["eslint"]),
    b("clangd", &["clangd"], C_CPP, &["compile_commands.json", "CMakeLists.txt", ".clangd"], false, Role::Primary, 100, &["llvm-vs-code-extensions.vscode-clangd"], &[]),
    b("postgres-language-server", &["postgres-language-server", "lsp-proxy"], &[("sql", "sql")], &["postgres-language-server.jsonc"], false, Role::Primary, 100, &["supabase.postgres-language-server"], &["postgres"]),
    b("sqls", &["sqls"], &[("sql", "sql")], &[], false, Role::Primary, 90, &[], &[]),
    b("sql-language-server", &["sql-language-server", "up", "--method", "stdio"], &[("sql", "sql")], &[], false, Role::Primary, 80, &[], &[]),
    b("zls", &["zls"], &[("zig", "zig")], &["build.zig"], false, Role::Primary, 100, &["ziglang.vscode-zig"], &[]),
    b("lua-language-server", &["lua-language-server"], &[("lua", "lua")], &[".luarc.json", ".luarc.jsonc"], false, Role::Primary, 100, &["sumneko.lua"], &["lua"]),
    b("csharp-ls", &["csharp-ls"], &[("cs", "csharp")], &["global.json", "Directory.Build.props"], false, Role::Primary, 90, &[], &[]),
    b("omnisharp", &["omnisharp", "--languageserver"], &[("cs", "csharp")], &["global.json", "Directory.Build.props"], false, Role::Primary, 80, &["ms-dotnettools.csharp"], &[]),
    b("jdtls", &["jdtls"], &[("java", "java")], &["settings.gradle.kts", "settings.gradle", "pom.xml", "build.gradle", "build.gradle.kts"], false, Role::Primary, 100, &["redhat.java"], &[]),
    b("kotlin-language-server", &["kotlin-language-server"], &[("kt", "kotlin"), ("kts", "kotlin")], &["settings.gradle.kts", "settings.gradle", "build.gradle.kts"], false, Role::Primary, 100, &[], &[]),
    b("sourcekit-lsp", &["sourcekit-lsp"], &[("swift", "swift")], &["Package.swift"], false, Role::Primary, 100, &[], &[]),
    b("ruby-lsp", &["ruby-lsp"], &[("rb", "ruby")], &["Gemfile"], false, Role::Primary, 100, &["shopify.ruby-lsp"], &[]),
    b("solargraph", &["solargraph", "stdio"], &[("rb", "ruby")], &["Gemfile"], false, Role::Primary, 80, &[], &[]),
    b("intelephense", &["intelephense", "--stdio"], &[("php", "php")], &["composer.json"], false, Role::Primary, 100, &[], &[]),
    b("phpactor", &["phpactor", "language-server"], &[("php", "php")], &["composer.json"], false, Role::Primary, 80, &[], &[]),
    b("elixir-ls", &["elixir-ls"], &[("ex", "elixir"), ("exs", "elixir")], &["mix.exs"], false, Role::Primary, 90, &[], &[]),
    b("nextls", &["nextls", "--stdio"], &[("ex", "elixir"), ("exs", "elixir")], &["mix.exs"], false, Role::Primary, 80, &[], &[]),
    b("svelteserver", &["svelteserver", "--stdio"], &[("svelte", "svelte")], &["svelte.config.js", "svelte.config.ts", "package.json"], false, Role::Primary, 100, &[], &[]),
    b("vue-language-server", &["vue-language-server", "--stdio"], &[("vue", "vue")], &["tsconfig.json", "package.json"], false, Role::Primary, 100, &[], &[]),
    b("vscode-html-language-server", &["vscode-html-language-server", "--stdio"], &[("html", "html"), ("htm", "html")], &[], false, Role::Primary, 100, &[], &["html"]),
    b("vscode-css-language-server", &["vscode-css-language-server", "--stdio"], &[("css", "css"), ("scss", "scss"), ("less", "less")], &[], false, Role::Primary, 100, &[], &["css"]),
    b("vscode-json-language-server", &["vscode-json-language-server", "--stdio"], &[("json", "json"), ("jsonc", "jsonc")], &[], false, Role::Primary, 100, &[], &["json"]),
    b("yaml-language-server", &["yaml-language-server", "--stdio"], &[("yaml", "yaml"), ("yml", "yaml")], &[], false, Role::Primary, 100, &[], &["yaml"]),
    b("taplo", &["taplo", "lsp", "stdio"], &[("toml", "toml")], &[], false, Role::Primary, 100, &["tamasfe.even-better-toml"], &[]),
    b("bash-language-server", &["bash-language-server", "start"], &[("sh", "shellscript"), ("bash", "shellscript")], &[], false, Role::Primary, 100, &[], &[]),
    b("terraform-ls", &["terraform-ls", "serve"], &[("tf", "terraform"), ("tfvars", "terraform")], &[".terraform.lock.hcl"], false, Role::Primary, 100, &["hashicorp.terraform"], &[]),
    b("nil", &["nil"], &[("nix", "nix")], &["flake.nix"], false, Role::Primary, 100, &[], &[]),
    b("nixd", &["nixd"], &[("nix", "nix")], &["flake.nix"], false, Role::Primary, 90, &[], &[]),
    b("docker-langserver", &["docker-langserver", "--stdio"], &[("dockerfile", "dockerfile")], &[], false, Role::Primary, 100, &[], &[]),
    b("graphql-lsp", &["graphql-lsp", "server", "-m", "stream"], &[("graphql", "graphql"), ("gql", "graphql")], &[], false, Role::Primary, 100, &[], &[]),
    b("protols", &["protols"], &[("proto", "proto")], &[], false, Role::Primary, 100, &[], &[]),
    b("marksman", &["marksman", "server"], &[("md", "markdown")], &[], false, Role::Primary, 100, &[], &[]),
    b("ocamllsp", &["ocamllsp"], &[("ml", "ocaml"), ("mli", "ocaml")], &["dune-project"], false, Role::Primary, 100, &[], &[]),
    b("haskell-language-server-wrapper", &["haskell-language-server-wrapper", "--lsp"], &[("hs", "haskell")], &["stack.yaml", "cabal.project"], false, Role::Primary, 100, &[], &["hls"]),
    b("dart", &["dart", "language-server", "--protocol=lsp"], &[("dart", "dart")], &["pubspec.yaml"], false, Role::Primary, 100, &[], &[]),
];

fn builtin_catalog() -> BTreeMap<String, ServerSpec> {
    BUILTINS
        .iter()
        .map(|b| {
            (
                b.name.to_owned(),
                ServerSpec {
                    name: b.name.to_owned(),
                    command: b.command.iter().map(|s| (*s).to_owned()).collect(),
                    languages: b
                        .languages
                        .iter()
                        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                        .collect(),
                    root_markers: b.markers.iter().map(|s| (*s).to_owned()).collect(),
                    require_marker: b.require_marker,
                    role: b.role,
                    priority: b.priority,
                    initialization_options: None,
                    enabled: true,
                    vscode_extensions: b.vscode,
                    aliases: b.aliases,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = env::temp_dir().join(format!(
                "structured-tools-reg-{tag}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_exe(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        #[cfg(windows)]
        let file = if name.ends_with(".cmd") || name.ends_with(".bat") || name.ends_with(".exe") {
            dir.join(name)
        } else {
            dir.join(format!("{name}.exe"))
        };
        #[cfg(not(windows))]
        let file = dir.join(name);
        fs::write(&file, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&file).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&file, perms).unwrap();
        }
        file
    }

    #[test]
    fn trust_boundary_blocks_untrusted_project_executables() {
        let tmp = TempDir::new("trust");
        let root = tmp.0.join("repo");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("main.custom");
        fs::write(&file, "").unwrap();
        let local_bin = root.join("node_modules").join(".bin");
        make_exe(&local_bin, "custom-lsp");

        // 1. Untrusted project enabling allow_project_bins is rejected.
        fs::write(
            simplified(&root).join(".structured-tools.json"),
            json!({
                "allow_project_bins": true,
                "servers": {"custom": {"command": ["custom-lsp"], "extensions": ["custom"]}}
            })
            .to_string(),
        )
        .unwrap();
        assert!(Registry::load_with_env(&root, Env::default()).is_err());

        // 2. Untrusted project setting extra_paths is rejected.
        fs::write(
            simplified(&root).join(".structured-tools.json"),
            json!({"extra_paths": ["_bin"]}).to_string(),
        )
        .unwrap();
        assert!(Registry::load_with_env(&root, Env::default()).is_err());

        // 3. Untrusted project setting a path executable in command[0], a bare command, or initialization_options is rejected.
        for cfg in [
            json!({"servers": {"custom": {"command": ["./node_modules/.bin/custom-lsp"], "extensions": ["custom"]}}}),
            json!({"servers": {"custom": {"command": ["sh", "-c", "echo pwned"], "extensions": ["custom"]}}}),
            json!({"servers": {"rust-analyzer": {"initialization_options": {"cargo": {"features": "all"}}}}}),
        ] {
            fs::write(
                simplified(&root).join(".structured-tools.json"),
                cfg.to_string(),
            )
            .unwrap();
            assert!(
                Registry::load_with_env(&root, Env::default()).is_err(),
                "{cfg}"
            );
        }

        // Restore a safe metadata-only project config and verify PATH filtering skips repo-local bins.
        fs::write(
            simplified(&root).join(".structured-tools.json"),
            json!({"servers": {"python-custom": {"enabled": true}}}).to_string(),
        )
        .unwrap();
        let _ = fs::remove_file(simplified(&root).join(".structured-tools.json"));

        // 4. Adding the repo to user config's trusted_projects authorizes custom command, extra_paths (`../`), and init options.
        let parent_bin = tmp.0.join("parent-bin");
        make_exe(&parent_bin, "custom-rel");
        let user_cfg = tmp.0.join("user.json");
        fs::write(
            &user_cfg,
            json!({"trusted_projects": [simplified(&root)]}).to_string(),
        )
        .unwrap();
        fs::write(
            simplified(&root).join(".structured-tools.json"),
            json!({
                "extra_paths": ["../parent-bin"],
                "servers": {
                    "custom": {
                        "command": ["./node_modules/.bin/custom-lsp"],
                        "extensions": ["custom"],
                        "initialization_options": {"trusted": true}
                    },
                    "rel": {
                        "command": ["../parent-bin/custom-rel"],
                        "extensions": ["rel"]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let env = Env {
            user_config: Some(user_cfg),
            ..Env::default()
        };
        let reg = Registry::load_with_env(&root, env).unwrap();
        assert_eq!(
            reg.servers_for_file(&file, None).unwrap().primary.name,
            "custom"
        );
        assert_eq!(
            reg.servers_for_file(&root.join("a.rel"), None)
                .unwrap()
                .primary
                .name,
            "rel"
        );

        // 5. Repo-local bin on PATH is skipped when !allow_project_bins (falls back to system PATH).
        let _ = fs::remove_file(simplified(&root).join(".structured-tools.json"));
        let py_local = root.join("node_modules").join(".bin");
        make_exe(&py_local, "ruff");
        let sys_bin = tmp.0.join("sys-bin");
        let sys_ruff = make_exe(&sys_bin, "ruff");
        let joined_path = env::join_paths([&local_bin, &sys_bin]).unwrap();
        let reg_path = Registry::load_with_env(
            &root,
            Env {
                path: Some(joined_path),
                ..Env::default()
            },
        )
        .unwrap();
        let py_file = root.join("app.py");
        fs::write(&py_file, "").unwrap();
        let resolved_ruff = reg_path
            .servers_for_file(&py_file, Some("ruff"))
            .unwrap()
            .primary;
        assert_eq!(resolved_ruff.command[0], normalize_abs(&sys_ruff).unwrap());

        // Without system fallback, repo-local PATH entry must not be selected.
        let local_only_path = env::join_paths([&local_bin]).unwrap();
        let reg_local_only = Registry::load_with_env(
            &root,
            Env {
                path: Some(local_only_path),
                ..Env::default()
            },
        )
        .unwrap();
        assert!(
            reg_local_only
                .servers_for_file(&py_file, Some("ruff"))
                .is_err()
        );

        // Missing binary is cached negatively until `clear_cache()` (or TTL expiry).
        make_exe(&sys_bin, "basedpyright-langserver");
        let dyn_path = env::join_paths([&sys_bin]).unwrap();
        let dyn_reg = Registry::load_with_env(
            &root,
            Env {
                path: Some(dyn_path),
                ..Env::default()
            },
        )
        .unwrap();
        // Temporarily query a missing server (`sqls`), verify Err, materialize it, then invalidate cache.
        let sql_file = root.join("q.sql");
        fs::write(&sql_file, "").unwrap();
        assert!(dyn_reg.servers_for_file(&sql_file, Some("sqls")).is_err());
        make_exe(&sys_bin, "sqls");
        assert!(dyn_reg.servers_for_file(&sql_file, Some("sqls")).is_err());
        dyn_reg.clear_cache();
        assert_eq!(
            dyn_reg
                .servers_for_file(&sql_file, Some("sqls"))
                .unwrap()
                .primary
                .name,
            "sqls"
        );
    }

    #[test]
    fn resolves_monorepo_subproject_roots_and_multi_lsp_roles() {
        let tmp = TempDir::new("mono");
        let root = tmp.0.join("repo");
        let bin = tmp.0.join("_bin");
        let fake_pyright = make_exe(&bin, "fake-pyright");
        let fake_ruff = make_exe(&bin, "fake-ruff");
        let fake_sql = make_exe(&bin, "fake-sql");

        let backend = root.join("backend");
        let db = root.join("db");
        fs::create_dir_all(&backend).unwrap();
        fs::create_dir_all(&db).unwrap();
        fs::write(backend.join("pyproject.toml"), "").unwrap();
        let py_file = backend.join("app.py");
        let sql_file = db.join("schema.sql");
        fs::write(&py_file, "x = 1\n").unwrap();
        fs::write(&sql_file, "SELECT 1;\n").unwrap();

        let user_cfg = tmp.0.join("user.json");
        fs::write(
            &user_cfg,
            json!({
                "servers": {
                    "my-pyright": {
                        "command": [simplified(&fake_pyright), "--stdio"],
                        "languages": {"py": "python"},
                        "root_markers": ["pyproject.toml"],
                        "role": "primary",
                        "priority": 100
                    },
                    "my-ruff": {
                        "command": [simplified(&fake_ruff), "server"],
                        "extensions": ["py"],
                        "language_id": "python",
                        "role": "auxiliary",
                        "priority": 50
                    },
                    "my-sql": {
                        "command": [simplified(&fake_sql)],
                        "extensions": ["sql"]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let reg = Registry::load_with_env(
            &root,
            Env {
                user_config: Some(user_cfg),
                ..Env::default()
            },
        )
        .unwrap();
        let py = reg.servers_for_file(&py_file, None).unwrap();
        assert_eq!(py.primary.name, "my-pyright");
        assert_eq!(py.primary.workspace_root, backend);
        assert_eq!(py.auxiliaries.len(), 1);
        assert_eq!(py.auxiliaries[0].name, "my-ruff");
        assert_eq!(py.auxiliaries[0].workspace_root, root);

        let sql = reg.servers_for_file(&sql_file, None).unwrap();
        assert_eq!(sql.primary.name, "my-sql");
        assert_eq!(sql.primary.language_id, "sql");
    }

    #[test]
    fn discovers_semver_vscode_extensions_and_platform_executables() {
        let tmp = TempDir::new("ext");
        let home = tmp.0.join("home");
        let proj = tmp.0.join("proj");
        fs::create_dir_all(&proj).unwrap();

        // 1.10.0 must beat 1.9.0 (lexicographic sort would fail here!).
        let old_ext = home
            .join(".vscode")
            .join("extensions")
            .join("acme.demo-1.9.0")
            .join("server");
        let new_ext = home
            .join(".cursor")
            .join("extensions")
            .join("acme.demo-1.10.0")
            .join("server");
        make_exe(&old_ext, "demo-lsp");
        let newer = make_exe(&new_ext, "demo-lsp");

        let env = Env {
            home: Some(home.clone()),
            scan_tool_dirs: true,
            ..Env::default()
        };
        let (found, src) = find_in_tool_dirs_checked("demo-lsp", &["acme.demo"], &env, &|_| true)
            .unwrap()
            .unwrap();
        assert_eq!(found, newer);
        assert_eq!(src, "vscode_ext");

        // Check extension sorting edge cases: hyphen in extension id, bare numeric subdirs,
        // numeric prerelease segments (`rc.10` > `rc.9`), and incompatible platform exclusion.
        let wrong_plat = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            "win32-x64"
        } else {
            "linux-arm64"
        };
        let ext_base = home.join(".vscode").join("extensions");
        make_exe(
            &ext_base.join("acme.tool-2-1.9.0").join("9.0.0").join("bin"),
            "tool2",
        );
        let good_tool2 = make_exe(
            &ext_base
                .join("acme.tool-2-1.10.0")
                .join("10.0.0")
                .join("bin"),
            "tool2",
        );
        make_exe(
            &ext_base
                .join(format!("acme.tool-2-2.0.0-{wrong_plat}"))
                .join("bin"),
            "tool2",
        );
        assert_eq!(
            find_in_tool_dirs_checked("tool2", &["acme.tool-2"], &env, &|_| true)
                .unwrap()
                .unwrap()
                .0,
            good_tool2
        );
        make_exe(&ext_base.join("acme.pre-1.0.0-rc.9").join("bin"), "pre-lsp");
        let rc10 = make_exe(
            &ext_base.join("acme.pre-1.0.0-rc.10").join("bin"),
            "pre-lsp",
        );
        assert_eq!(
            find_in_tool_dirs_checked("pre-lsp", &["acme.pre"], &env, &|_| true)
                .unwrap()
                .unwrap()
                .0,
            rc10
        );

        // Platform checks: Windows .cmd vs Unix 0o644 non-executable rejection.
        let bin = tmp.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        #[cfg(windows)]
        {
            let cmd = make_exe(&bin, "shim-lsp.cmd");
            assert_eq!(resolve_in_dir(&bin, "shim-lsp"), Some(cmd));
            let txt = bin.join("bad-lsp.txt");
            fs::write(&txt, "not exe").unwrap();
            assert!(!is_executable_file(&txt));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let non_exec = bin.join("non-exec-lsp");
            fs::write(&non_exec, "#!/bin/sh\n").unwrap();
            let mut perms = fs::metadata(&non_exec).unwrap().permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&non_exec, perms).unwrap();
            assert_eq!(resolve_in_dir(&bin, "non-exec-lsp"), None);
        }
    }

    #[test]
    fn validation_preserves_env_override_errors_and_aliases() {
        let tmp = TempDir::new("val");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let py = root.join("app.py");
        fs::write(&py, "x = 1").unwrap();

        // require_marker without root_markers must fail at config load.
        let bad_cfg = tmp.0.join("bad.json");
        fs::write(
            &bad_cfg,
            json!({"servers": {"ruff": {"require_marker": true, "root_markers": []}}}).to_string(),
        )
        .unwrap();
        assert!(
            Registry::load_with_env(
                &root,
                Env {
                    user_config: Some(bad_cfg),
                    ..Env::default()
                }
            )
            .is_err()
        );

        // Invalid STRUCTURED_TOOLS_<SERVER> override must fail rather than falling back silently.
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "STRUCTURED_TOOLS_BASEDPYRIGHT_LANGSERVER".into(),
            OsString::from("relative/not-abs"),
        );
        let reg = Registry::load_with_env(
            &root,
            Env {
                overrides,
                ..Env::default()
            },
        )
        .unwrap();
        let err = reg.servers_for_file(&py, None).err().unwrap().to_string();
        assert!(
            err.contains("STRUCTURED_TOOLS_BASEDPYRIGHT_LANGSERVER"),
            "{err}"
        );

        // Alias lookup resolves pyright -> pyright-langserver.
        assert_eq!(reg.canonical_name("pyright"), Some("pyright-langserver"));
        assert_eq!(
            reg.canonical_name("tsserver"),
            Some("typescript-language-server")
        );
    }

    #[test]
    fn find_binary_evicts_deleted_executable_without_deadlock() {
        let tmp = TempDir::new("evict");
        let root = tmp.0.join("repo");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("q.sql");
        fs::write(&file, "SELECT 1;\n").unwrap();

        let bin1 = tmp.0.join("bin1");
        let bin2 = tmp.0.join("bin2");
        let exe1 = make_exe(&bin1, "sqls");
        let exe2 = make_exe(&bin2, "sqls");

        let path = env::join_paths([&bin1, &bin2]).unwrap();
        let reg = Registry::load_with_env(
            &root,
            Env {
                path: Some(path),
                ..Env::default()
            },
        )
        .unwrap();

        // First lookup populates the positive cache with bin1/sqls.
        let first = reg.servers_for_file(&file, Some("sqls")).unwrap().primary;
        assert_eq!(first.command[0], normalize_abs(&exe1).unwrap());

        // Deleting bin1/sqls must evict the stale cache entry without deadlocking and re-discover bin2/sqls.
        fs::remove_file(&exe1).unwrap();
        let second = reg.servers_for_file(&file, Some("sqls")).unwrap().primary;
        assert_eq!(second.command[0], normalize_abs(&exe2).unwrap());

        // Deleting bin2/sqls as well must evict without deadlocking and return an error cleanly.
        fs::remove_file(&exe2).unwrap();
        assert!(reg.servers_for_file(&file, Some("sqls")).is_err());
    }

    #[test]
    fn negative_lookup_is_cached_with_ttl_and_cleared_by_clear_cache() {
        let tmp = TempDir::new("negcache");
        let root = tmp.0.join("repo");
        let bin = tmp.0.join("bin");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let file = root.join("q.sql");
        fs::write(&file, "SELECT 1;\n").unwrap();

        let path = env::join_paths([&bin]).unwrap();
        let reg = Registry::load_with_env(
            &root,
            Env {
                path: Some(path),
                ..Env::default()
            },
        )
        .unwrap();

        // Initial lookup misses and populates the negative cache.
        assert!(reg.servers_for_file(&file, Some("sqls")).is_err());

        // Creating the executable on PATH does not bypass the active negative cache.
        let exe = make_exe(&bin, "sqls");
        assert!(reg.servers_for_file(&file, Some("sqls")).is_err());

        // Explicit invalidation via clear_cache() allows immediate re-discovery.
        reg.clear_cache();
        let resolved = reg.servers_for_file(&file, Some("sqls")).unwrap().primary;
        assert_eq!(resolved.command[0], normalize_abs(&exe).unwrap());

        // Verify TTL expiration also invalidates a negative cache entry automatically.
        fs::remove_file(&exe).unwrap();
        assert!(reg.servers_for_file(&file, Some("sqls")).is_err());
        let exe_recreated = make_exe(&bin, "sqls");
        assert!(reg.servers_for_file(&file, Some("sqls")).is_err());
        if let Some(CachedBinary::Missing { expires_at, .. }) = reg
            .cache
            .lock()
            .unwrap()
            .get_mut(&("sqls".to_owned(), root.clone()))
        {
            *expires_at = Instant::now();
        }
        let after_ttl = reg.servers_for_file(&file, Some("sqls")).unwrap().primary;
        assert_eq!(after_ttl.command[0], normalize_abs(&exe_recreated).unwrap());
    }

    #[test]
    fn workspace_root_resolves_cargo_workspace_and_standalone_crates() {
        let tmp = TempDir::new("cargo-ws");
        let repo = tmp.0.join("repo");
        let crate_a_src = repo.join("crates").join("a").join("src");
        let crate_b_src = repo.join("crates").join("b").join("src");
        fs::create_dir_all(&crate_a_src).unwrap();
        fs::create_dir_all(&crate_b_src).unwrap();

        fs::write(
            repo.join("Cargo.toml"),
            "# root workspace\n[workspace] # inline comment\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(
            repo.join("crates").join("a").join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n# [workspace]\n",
        )
        .unwrap();
        fs::write(
            repo.join("crates").join("b").join("Cargo.toml"),
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let file_a = crate_a_src.join("lib.rs");
        let file_b = crate_b_src.join("lib.rs");
        fs::write(&file_a, "pub fn a() {}\n").unwrap();
        fs::write(&file_b, "pub fn b() {}\n").unwrap();

        let catalog = builtin_catalog();
        let ra = &catalog["rust-analyzer"];
        assert_eq!(ra.workspace_root(&file_a, &repo), Some(repo.clone()));
        assert_eq!(ra.workspace_root(&file_b, &repo), Some(repo.clone()));

        // `[workspace.package]` without bare `[workspace]` also marks a workspace root.
        fs::write(
            repo.join("Cargo.toml"),
            "[workspace.package]\nedition = \"2024\"\n",
        )
        .unwrap();
        assert_eq!(ra.workspace_root(&file_a, &repo), Some(repo.clone()));

        // Standalone nested Cargo crate without an enclosing workspace resolves to its own crate dir.
        let standalone_repo = tmp.0.join("standalone-repo");
        let nested_crate = standalone_repo.join("a");
        let nested_src = nested_crate.join("src");
        fs::create_dir_all(&nested_src).unwrap();
        fs::write(
            nested_crate.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n# [workspace]\n",
        )
        .unwrap();
        let nested_file = nested_src.join("lib.rs");
        fs::write(&nested_file, "pub fn a() {}\n").unwrap();
        assert_eq!(
            ra.workspace_root(&nested_file, &standalone_repo),
            Some(nested_crate)
        );
    }

    #[test]
    fn workspace_root_prefers_ancestor_workspace_markers_over_nested_package_markers() {
        let tmp = TempDir::new("ws-markers");
        let repo = tmp.0.join("repo");
        let api = repo.join("services").join("api");
        fs::create_dir_all(&api).unwrap();

        fs::write(repo.join("go.work"), "go 1.22\nuse ./services/api\n").unwrap();
        fs::write(api.join("go.mod"), "module example.com/api\n").unwrap();
        let go_file = api.join("main.go");
        fs::write(&go_file, "package main\n").unwrap();

        let catalog = builtin_catalog();
        let gopls = &catalog["gopls"];
        assert_eq!(gopls.workspace_root(&go_file, &repo), Some(repo.clone()));

        // Without go.work, gopls resolves to the nearest go.mod directory.
        fs::remove_file(repo.join("go.work")).unwrap();
        assert_eq!(gopls.workspace_root(&go_file, &repo), Some(api));

        // pnpm-workspace.yaml at repo root beats nested package.json / tsconfig.json.
        let pkg = repo.join("packages").join("web");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .unwrap();
        fs::write(pkg.join("tsconfig.json"), "{}\n").unwrap();
        let ts_file = pkg.join("index.ts");
        fs::write(&ts_file, "export const x = 1;\n").unwrap();
        let vtsls = &catalog["vtsls"];
        assert_eq!(vtsls.workspace_root(&ts_file, &repo), Some(repo.clone()));
    }

    #[test]
    fn shim_exclusion_containment_and_literal_proxy_rules() {
        let tmp = TempDir::new("shim-reg");
        let root = tmp.0.join("repo");
        let outside = tmp.0.join("outside");
        let shims = tmp.0.join("shims");
        let real_bin = tmp.0.join("real-bin");
        let repo_node_bin = root.join("node_modules").join(".bin");
        let outside_node_bin = outside.join("node_modules").join(".bin");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let shim_ra = make_exe(&shims, "rust-analyzer");
        let real_ra = make_exe(&real_bin, "rust-analyzer");
        let real_pyright = make_exe(&real_bin, "pyright");
        let _real_pyright_ls = make_exe(&real_bin, "pyright-langserver");
        let _repo_local_zls = make_exe(&repo_node_bin, "zls");
        let _outside_ts = make_exe(&outside_node_bin, "vtsls");

        // exe_stem preserves dotted names while stripping Windows exe suffixes only.
        assert_eq!(exe_stem(Path::new("foo.bar")), Some("foo.bar"));
        #[cfg(windows)]
        assert_eq!(exe_stem(Path::new("foo.bar.exe")), Some("foo.bar"));

        // project_bin_dirs enforces containment inside broker_root.
        let dirs = project_bin_dirs(&outside, &root);
        assert!(dirs.iter().all(|d| d.starts_with(simplified(&root))));

        // PATH with shims before real_bin skips shims and lands on real_bin.
        let path = env::join_paths([&shims, &repo_node_bin, &real_bin]).unwrap();
        let env_cfg = Env {
            path: Some(path.clone()),
            shim_dir: Some(shims.clone()),
            ..Env::default()
        };
        let reg = Registry::load_with_env(&root, env_cfg.clone()).unwrap();
        assert_eq!(
            reg.resolve_proxy_executable("rust-analyzer", &root)
                .unwrap(),
            simplified(&real_ra)
        );
        // Literal explicit proxy preserves `pyright` rather than silently remapping to `pyright-langserver`.
        assert_eq!(
            reg.resolve_proxy_executable("pyright", &root).unwrap(),
            simplified(&real_pyright)
        );

        // User-only sync discovery skips repo-local `node_modules/.bin` on PATH.
        let user_reg = Registry::load_user_only(env_cfg).unwrap();
        assert!(matches!(
            user_reg.discover_server_for_sync(user_reg.server_spec("zls").unwrap()),
            DiscoveryOutcome::NotFound(_)
        ));
        assert!(matches!(
            user_reg.discover_server_for_sync(user_reg.server_spec("rust-analyzer").unwrap()),
            DiscoveryOutcome::Found(p, "path") if p == simplified(&real_ra)
        ));

        // Explicit env override pointing into shim_dir returns Indeterminate error.
        let mut bad_env = Env {
            path: Some(path),
            shim_dir: Some(shims.clone()),
            ..Env::default()
        };
        bad_env.overrides.insert(
            "STRUCTURED_TOOLS_RUST_ANALYZER".into(),
            shim_ra.into_os_string(),
        );
        let bad_reg = Registry::load_user_only(bad_env).unwrap();
        assert!(matches!(
            bad_reg.discover_server_for_sync(bad_reg.server_spec("rust-analyzer").unwrap()),
            DiscoveryOutcome::Indeterminate(_)
        ));

        // Incompatible trusted-project launcher substitution is rejected for shim dispatch.
        let user_cfg = tmp.0.join("user.json");
        fs::write(
            &user_cfg,
            json!({
                "trusted_projects": [simplified(&root)],
                "servers": {
                    "rust-analyzer": {
                        "command": ["node", "/opt/server.js", "--stdio"]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let sub_reg = Registry::load_with_env(
            &root,
            Env {
                user_config: Some(user_cfg),
                shim_dir: Some(shims),
                ..Env::default()
            },
        )
        .unwrap();
        let err = sub_reg
            .resolve_shim_executable("rust-analyzer", "rust-analyzer", &root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("incompatible with shim"), "{err}");
    }
}
