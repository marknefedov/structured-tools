//! First-class PATH shim management and `argv[0]` dispatch for transparent LSP multiplexing.
use crate::lsp::{
    INTERNAL_BROKER_ENV, SHIM_DEPTH_ENV, UPSTREAM_ENV, same_dir_path, sanitize_child_path,
    simplified,
};
use crate::registry::{
    DiscoveryOutcome, Env, Registry, ServerSpec, exe_stem, is_forbidden_shim_target,
    mise_shims_dirs, normalize_abs, resolve_in_dir, user_home,
};
use crate::{Error, Result, VERSION, mux};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
#[cfg(any(windows, test))]
use std::io::Read;
use std::io::{IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MANIFEST_VERSION: u64 = 1;
const MANIFEST_FILE: &str = ".structured-tools-shims.json";
const LOCK_FILE: &str = ".structured-tools-shims.lock";
const MAX_SHIM_DEPTH: u32 = 2;

const GENERIC_INTERPRETERS: &[&str] = &[
    "bash",
    "bun",
    "cargo",
    "cmd",
    "deno",
    "dotnet",
    "go",
    "java",
    "mise",
    "node",
    "npx",
    "perl",
    "php",
    "powershell",
    "pwsh",
    "python",
    "python3",
    "ruby",
    "sh",
    "structured-tools",
    "uv",
    "uvx",
];

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Dedicated LSP servers that use a subcommand launcher and are safe to include in `shim sync`.
const DEDICATED_SUBCOMMAND_SERVERS: &[&str] = &[
    "bash-language-server",
    "graphql-lsp",
    "marksman",
    "postgres-language-server",
    "sql-language-server",
    "terraform-ls",
];

/// General-purpose compilers that advertise an LSP flag and must remain opt-in (`shim add`).
const SYNC_EXCLUDED_EXECUTABLES: &[&str] = &["solc"];

/// Resolve the shim directory path. Returns `Err` if `STRUCTURED_TOOLS_SHIM_DIR` is set
/// to a non-absolute path.
pub fn shim_dir() -> Result<Option<PathBuf>> {
    shim_dir_from_env(
        env::var_os("STRUCTURED_TOOLS_SHIM_DIR").as_deref(),
        env::var_os("LOCALAPPDATA").as_deref(),
        env::var_os("XDG_DATA_HOME").as_deref(),
        user_home().as_deref(),
    )
}

pub fn shim_dir_from_env(
    override_dir: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&Path>,
) -> Result<Option<PathBuf>> {
    if let Some(raw) = override_dir
        && !raw.is_empty()
    {
        let p = PathBuf::from(raw);
        ensure!(
            p.is_absolute(),
            "STRUCTURED_TOOLS_SHIM_DIR must be an absolute directory path"
        );
        return Ok(Some(normalize_abs(&p)?));
    }
    #[cfg(windows)]
    {
        let _ = xdg_data_home;
        if let Some(local) = local_appdata.filter(|v| !v.is_empty()) {
            let p = PathBuf::from(local);
            if p.is_absolute() {
                return Ok(Some(normalize_abs(
                    &p.join("structured-tools").join("shims"),
                )?));
            }
        }
        if let Some(home) = home {
            return Ok(Some(normalize_abs(
                &home
                    .join(".local")
                    .join("share")
                    .join("structured-tools")
                    .join("shims"),
            )?));
        }
        Ok(None)
    }
    #[cfg(not(windows))]
    {
        let _ = local_appdata;
        if let Some(xdg) = xdg_data_home.filter(|v| !v.is_empty()) {
            let p = PathBuf::from(xdg);
            if p.is_absolute() {
                return Ok(Some(normalize_abs(
                    &p.join("structured-tools").join("shims"),
                )?));
            }
        }
        if let Some(home) = home {
            return Ok(Some(normalize_abs(
                &home
                    .join(".local")
                    .join("share")
                    .join("structured-tools")
                    .join("shims"),
            )?));
        }
        Ok(None)
    }
}

fn require_shim_dir() -> Result<PathBuf> {
    shim_dir()?.ok_or_else(|| {
        Error::from("cannot determine shim directory; set STRUCTURED_TOOLS_SHIM_DIR")
    })
}

fn shim_filename(name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{name}.exe")
    }
    #[cfg(not(windows))]
    {
        name.to_owned()
    }
}

/// Normalize and strictly validate a shim executable name.
pub fn validate_shim_name(raw: &str) -> Result<String> {
    let trimmed = raw;
    ensure!(!trimmed.is_empty(), "shim name must not be empty");
    ensure!(trimmed.len() <= 128, "shim name {raw:?} is too long");
    ensure!(
        !trimmed.chars().any(|c| c == '\0' || c.is_control()),
        "shim name {raw:?} contains control characters"
    );
    ensure!(
        !trimmed.contains('/') && !trimmed.contains('\\') && !trimmed.contains(':'),
        "shim name {raw:?} must be a single filename without path separators or colons"
    );
    ensure!(
        trimmed != "." && trimmed != "..",
        "shim name {raw:?} is invalid"
    );
    ensure!(
        !trimmed.starts_with(' ') && !trimmed.ends_with([' ', '.']),
        "shim name {raw:?} must not have leading/trailing spaces or trailing dots"
    );
    let normalized = {
        #[cfg(windows)]
        {
            if trimmed.len() > 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
                &trimmed[..trimmed.len() - 4]
            } else {
                trimmed
            }
        }
        #[cfg(not(windows))]
        {
            trimmed
        }
    };
    ensure!(!normalized.is_empty(), "shim name {raw:?} is invalid");
    ensure!(
        normalized != "." && normalized != ".." && !normalized.ends_with([' ', '.']),
        "shim name {raw:?} is invalid"
    );
    let base_before_dot = normalized
        .split('.')
        .next()
        .unwrap_or(normalized)
        .to_ascii_lowercase();
    ensure!(
        !RESERVED_WINDOWS_NAMES.contains(&base_before_dot.as_str()),
        "shim name {raw:?} uses a reserved Windows device name"
    );
    let lower = normalized.to_ascii_lowercase();
    ensure!(
        !GENERIC_INTERPRETERS.contains(&lower.as_str()),
        "refusing to create a shim for generic runtime/tool {normalized:?}"
    );
    Ok(normalized.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShimOrigin {
    Sync,
    Manual,
}

impl ShimOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Manual => "manual",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        match s {
            "sync" => Ok(Self::Sync),
            "manual" => Ok(Self::Manual),
            _ => Err(format!("invalid shim origin {s:?}").into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShimKind {
    Symlink,
    Hardlink,
    Copy,
}

impl ShimKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Symlink => "symlink",
            Self::Hardlink => "hardlink",
            Self::Copy => "copy",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        match s {
            "symlink" => Ok(Self::Symlink),
            "hardlink" => Ok(Self::Hardlink),
            "copy" => Ok(Self::Copy),
            _ => Err(format!("invalid shim kind {s:?}").into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShimEntry {
    pub server: String,
    pub origin: ShimOrigin,
    pub kind: ShimKind,
    pub source_exe: String,
    pub source_version: String,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub shims: BTreeMap<String, ShimEntry>,
}

impl Manifest {
    fn parse(text: &str, path: &Path) -> Result<Self> {
        let val: Value = serde_json::from_str(text)
            .map_err(|e| Error::from(e).context(format!("parsing {}", path.display())))?;
        let obj = val
            .as_object()
            .ok_or_else(|| format!("{}: expected JSON object", path.display()))?;
        let version = obj
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("{}: missing numeric manifest version", path.display()))?;
        ensure!(
            version == MANIFEST_VERSION,
            "{}: unsupported manifest version {version} (expected {MANIFEST_VERSION}); upgrade structured-tools or recreate shims",
            path.display()
        );
        let shims_obj = obj
            .get("shims")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{}: missing shims object", path.display()))?;
        let mut shims = BTreeMap::new();
        let mut lower_seen: BTreeMap<String, String> = BTreeMap::new();
        for (raw_name, raw_entry) in shims_obj {
            let name = validate_shim_name(raw_name).map_err(|e| {
                e.context(format!(
                    "{}: invalid shim entry {raw_name:?}",
                    path.display()
                ))
            })?;
            ensure!(
                name == *raw_name,
                "{}: shim entry {raw_name:?} is not canonical (expected {name:?})",
                path.display()
            );
            #[cfg(windows)]
            {
                let low = name.to_ascii_lowercase();
                if let Some(prev) = lower_seen.insert(low, name.clone()) {
                    return Err(format!(
                        "{}: case-colliding shim entries {prev:?} and {name:?}",
                        path.display()
                    )
                    .into());
                }
            }
            #[cfg(not(windows))]
            let _ = &mut lower_seen;

            let eobj = raw_entry
                .as_object()
                .ok_or_else(|| format!("{}: shim {name:?} must be an object", path.display()))?;
            let str_field = |field: &str| -> Result<String> {
                eobj.get(field)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        format!(
                            "{}: shim {name:?} missing string field {field:?}",
                            path.display()
                        )
                        .into()
                    })
            };
            let server = str_field("server")?;
            let origin = ShimOrigin::parse(&str_field("origin")?)?;
            let kind = ShimKind::parse(&str_field("kind")?)?;
            let source_exe = str_field("source_exe")?;
            let source_version = str_field("source_version")?;
            let sha256 = match eobj.get("sha256") {
                None | Some(Value::Null) => None,
                Some(Value::String(s))
                    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    Some(s.to_ascii_lowercase())
                }
                Some(_) => {
                    return Err(format!(
                        "{}: shim {name:?} has invalid sha256 digest",
                        path.display()
                    )
                    .into());
                }
            };
            shims.insert(
                name,
                ShimEntry {
                    server,
                    origin,
                    kind,
                    source_exe,
                    source_version,
                    sha256,
                },
            );
        }
        Ok(Self { shims })
    }

    fn to_json_pretty(&self) -> Result<String> {
        let mut shims_map = Map::new();
        for (name, entry) in &self.shims {
            let mut obj = Map::new();
            obj.insert("server".into(), json!(entry.server));
            obj.insert("origin".into(), json!(entry.origin.as_str()));
            obj.insert("kind".into(), json!(entry.kind.as_str()));
            obj.insert("source_exe".into(), json!(entry.source_exe));
            obj.insert("source_version".into(), json!(entry.source_version));
            if let Some(ref digest) = entry.sha256 {
                obj.insert("sha256".into(), json!(digest));
            }
            shims_map.insert(name.clone(), Value::Object(obj));
        }
        let root = json!({
            "version": MANIFEST_VERSION,
            "shims": Value::Object(shims_map),
        });
        Ok(serde_json::to_string_pretty(&root)? + "\n")
    }

    fn lookup(&self, name: &str) -> Option<(&str, &ShimEntry)> {
        if let Some((k, v)) = self.shims.get_key_value(name) {
            return Some((k.as_str(), v));
        }
        #[cfg(windows)]
        {
            for (k, v) in &self.shims {
                if k.eq_ignore_ascii_case(name) {
                    return Some((k.as_str(), v));
                }
            }
        }
        None
    }
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

fn read_manifest_if_present(dir: &Path) -> Result<Option<Manifest>> {
    let path = manifest_path(dir);
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::read_to_string(&path) {
            Ok(text) => return Manifest::parse(&text, &path).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if is_transient_share_error(&e) && attempt < 4 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return Err(Error::from(e).context(format!("reading {}", path.display())));
            }
        }
    }
    Err(Error::from(last_err.unwrap()).context(format!("reading {}", path.display())))
}

fn is_transient_share_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(32 | 33))
}

fn write_manifest_atomic(dir: &Path, manifest: &Manifest) -> Result<()> {
    let dest = manifest_path(dir);
    let data = manifest.to_json_pretty()?;
    let nonce = unique_nonce();
    let tmp = dir.join(format!(".structured-tools-manifest-{nonce}.tmp"));
    let write_res = (|| -> Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn acquire_dir_lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)
        .map_err(|e| Error::from(e).context(format!("creating {}", dir.display())))?;
    let lock_path = dir.join(LOCK_FILE);
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(4); // FILE_SHARE_DELETE
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| Error::from(e).context(format!("opening {}", lock_path.display())))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(_) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                return Err(format!(
                    "shim directory {} is locked by another structured-tools process; retry shortly",
                    dir.display()
                )
                .into());
            }
        }
    }
}

fn unique_nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}", std::process::id(), nanos)
}

// --- Pure-Rust FIPS 180-4 SHA-256 (zero external dependencies) ---

#[cfg(test)]
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finish_hex()
}

#[cfg(any(windows, test))]
fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .map_err(|e| Error::from(e).context(format!("reading {}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish_hex())
}

#[cfg(any(windows, test))]
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

#[cfg(any(windows, test))]
impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_len = self.total_len.wrapping_add(input.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let block: [u8; 64] = input[..64].try_into().unwrap();
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finish_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = 64 - self.buf_len;
            self.update(&vec![0u8; pad]);
        }
        let zeros = 56 - self.buf_len;
        if zeros > 0 {
            self.update(&vec![0u8; zeros]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i],
                block[4 * i + 1],
                block[4 * i + 2],
                block[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (k, word) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(*word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

// --- Positive Invocation Classifier ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportSelector {
    Flag(String),
    FlagValue(String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvocationClass {
    Dedicated,
    ExplicitTransport {
        selector: String,
    },
    Subcommand {
        prefix: Vec<String>,
        selectors: Vec<TransportSelector>,
    },
    ExactFallback(Vec<String>),
}

const RECOGNIZED_TRANSPORT_FLAGS: &[&str] = &["--stdio", "--languageserver", "--lsp", "--server"];
const VALUE_TRANSPORT_FLAGS: &[&str] = &["--method", "-m", "--protocol"];

pub fn classify_spec(spec: &ServerSpec) -> InvocationClass {
    let args = if spec.command.len() > 1 {
        &spec.command[1..]
    } else {
        &[]
    };
    if args.is_empty() {
        return InvocationClass::Dedicated;
    }

    // Collect leading non-flag subcommand tokens.
    let sub_len = args.iter().take_while(|a| !a.starts_with('-')).count();

    if sub_len > 0 {
        let prefix: Vec<String> = args[..sub_len].to_vec();
        let rest = &args[sub_len..];
        let mut selectors = Vec::new();
        let mut i = 0;
        let mut unknown = false;
        while i < rest.len() {
            let tok = rest[i].as_str();
            if RECOGNIZED_TRANSPORT_FLAGS.contains(&tok) {
                selectors.push(TransportSelector::Flag(tok.to_owned()));
                i += 1;
            } else if let Some((flag, val)) = tok.split_once('=')
                && VALUE_TRANSPORT_FLAGS.contains(&flag)
                && !val.is_empty()
            {
                selectors.push(TransportSelector::FlagValue(
                    flag.to_owned(),
                    val.to_owned(),
                ));
                i += 1;
            } else if VALUE_TRANSPORT_FLAGS.contains(&tok) && i + 1 < rest.len() {
                selectors.push(TransportSelector::FlagValue(
                    tok.to_owned(),
                    rest[i + 1].clone(),
                ));
                i += 2;
            } else {
                unknown = true;
                break;
            }
        }
        if !unknown {
            return InvocationClass::Subcommand { prefix, selectors };
        }
        return InvocationClass::ExactFallback(args.to_vec());
    }

    // No leading subcommand: look for a single recognized transport selector flag.
    let mut found_selector: Option<String> = None;
    for tok in args {
        if RECOGNIZED_TRANSPORT_FLAGS.contains(&tok.as_str()) {
            if found_selector.is_some() {
                return InvocationClass::ExactFallback(args.to_vec());
            }
            found_selector = Some(tok.clone());
        }
    }
    if let Some(selector) = found_selector {
        return InvocationClass::ExplicitTransport { selector };
    }
    InvocationClass::ExactFallback(args.to_vec())
}

fn is_global_passthrough_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-h" | "--help"
            | "-V"
            | "--version"
            | "--show-eula"
            | "--reset-eula"
            | "--print-config-schema"
            | "--check"
            | "--socket"
            | "--unix-socket"
            | "--port"
            | "--client"
            | "-listen"
            | "--listen"
            | "-remote"
            | "--remote"
            | "--node-ipc"
            | "--ipc"
            | "--pipe"
            | "--stdio=false"
    ) || arg.starts_with("--check=")
        || arg.starts_with("--socket=")
        || arg.starts_with("--unix-socket=")
        || arg.starts_with("--port=")
        || arg.starts_with("-listen=")
        || arg.starts_with("--listen=")
        || arg.starts_with("-remote=")
        || arg.starts_with("--remote=")
        || arg.starts_with("--pipe=")
}

fn passthrough_env_enabled(val: Option<&OsStr>) -> bool {
    let Some(v) = val.and_then(OsStr::to_str) else {
        return val.is_some_and(|s| !s.is_empty());
    };
    let trimmed = v.trim();
    !trimmed.is_empty()
        && trimmed != "0"
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
}

pub fn should_multiplex(
    server_name: &str,
    class: &InvocationClass,
    args: &[OsString],
    stdin_is_terminal: bool,
    passthrough_env: Option<&OsStr>,
) -> bool {
    if passthrough_env_enabled(passthrough_env) || stdin_is_terminal {
        return false;
    }

    // Explicitly treat a leading `--` as passthrough BEFORE truncating at `--`,
    // so a dedicated server never sees an empty slice and mistakenly selects mux mode.
    if args.first().is_some_and(|a| a == "--") {
        return false;
    }

    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let effective = &args[..end];

    // Scan pre-`--` args for global passthrough / non-stdio flags.
    for arg in effective {
        if let Some(s) = arg.to_str()
            && is_global_passthrough_flag(s)
        {
            return false;
        }
    }

    match class {
        InvocationClass::Dedicated => {
            if effective.is_empty() {
                return true;
            }
            let Some(first) = effective[0].to_str() else {
                return false;
            };
            if server_name.eq_ignore_ascii_case("gopls") && first == "serve" {
                return true;
            }
            first.starts_with('-') && first != "--"
        }
        InvocationClass::ExplicitTransport { selector } => {
            let Some(first) = effective.first().and_then(|a| a.to_str()) else {
                return false;
            };
            if !first.starts_with('-') || first == "--" {
                return false;
            }
            // Reject conflicting transport flags (e.g. --stdio alongside --method socket).
            if has_conflicting_transport(effective, &[]) {
                return false;
            }
            effective
                .iter()
                .any(|a| a.to_str().is_some_and(|s| s == selector))
        }
        InvocationClass::Subcommand { prefix, selectors } => {
            if effective.len() < prefix.len() {
                return false;
            }
            for (expected, actual) in prefix.iter().zip(effective.iter()) {
                if actual.to_str() != Some(expected.as_str()) {
                    return false;
                }
            }
            let rest = &effective[prefix.len()..];
            if has_conflicting_transport(rest, selectors) {
                return false;
            }
            for sel in selectors {
                if !selector_present(rest, sel) {
                    return false;
                }
            }
            true
        }
        InvocationClass::ExactFallback(expected) => {
            if effective.len() != expected.len() {
                return false;
            }
            effective
                .iter()
                .zip(expected.iter())
                .all(|(a, e)| a.to_str() == Some(e.as_str()))
        }
    }
}

fn selector_present(args: &[OsString], sel: &TransportSelector) -> bool {
    match sel {
        TransportSelector::Flag(flag) => args.iter().any(|a| a.to_str() == Some(flag.as_str())),
        TransportSelector::FlagValue(flag, expected_val) => {
            let eq_form = format!("{flag}={expected_val}");
            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].to_str() {
                    if s == eq_form {
                        return true;
                    }
                    if s == flag
                        && args
                            .get(i + 1)
                            .and_then(|v| v.to_str())
                            .is_some_and(|v| v == expected_val)
                    {
                        return true;
                    }
                }
                i += 1;
            }
            false
        }
    }
}

fn has_conflicting_transport(args: &[OsString], allowed: &[TransportSelector]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let Some(s) = args[i].to_str() else {
            i += 1;
            continue;
        };
        if let Some((flag, val)) = s.split_once('=')
            && VALUE_TRANSPORT_FLAGS.contains(&flag)
        {
            let ok = allowed.iter().any(
                |sel| matches!(sel, TransportSelector::FlagValue(f, v) if f == flag && v == val),
            );
            if !ok {
                return true;
            }
            i += 1;
            continue;
        }
        if VALUE_TRANSPORT_FLAGS.contains(&s) {
            let Some(val) = args.get(i + 1).and_then(|v| v.to_str()) else {
                return true;
            };
            let ok = allowed
                .iter()
                .any(|sel| matches!(sel, TransportSelector::FlagValue(f, v) if f == s && v == val));
            if !ok {
                return true;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Conservative automatic eligibility policy for `structured-tools shim sync`.
pub fn is_sync_eligible(spec: &ServerSpec) -> bool {
    if !spec.enabled || spec.command.is_empty() {
        return false;
    }
    let prog = &spec.command[0];
    if Path::new(prog).components().count() > 1 {
        return false;
    }
    let Ok(clean_name) = validate_shim_name(prog) else {
        return false;
    };
    let lower = clean_name.to_ascii_lowercase();
    if SYNC_EXCLUDED_EXECUTABLES.contains(&lower.as_str()) {
        return false;
    }
    if spec.command.len() == 1 {
        return true;
    }
    if spec.command.len() == 2
        && matches!(
            spec.command[1].as_str(),
            "--stdio" | "--languageserver" | "--lsp"
        )
    {
        return true;
    }
    DEDICATED_SUBCOMMAND_SERVERS.contains(&spec.name.as_str())
}

// --- argv[0] Shim Detection & Dispatch ---

/// Check whether this process was invoked as a managed shim and, if so, handle it.
/// Returns `Ok(None)` for normal `structured-tools` CLI/MCP execution.
pub fn maybe_dispatch() -> Result<Option<ExitCode>> {
    let Some(arg0) = env::args_os().next() else {
        return Ok(None);
    };
    let arg0_path = Path::new(&arg0);
    let Some(raw_stem) = exe_stem(arg0_path) else {
        return Ok(None);
    };
    if raw_stem.eq_ignore_ascii_case("structured-tools") {
        return Ok(None);
    }

    let shim_dir = match shim_dir() {
        Ok(Some(d)) => d,
        Ok(None) => return Ok(None),
        Err(_) => return Ok(None),
    };

    if !invoked_from_shim_dir(&arg0, &shim_dir) {
        return Ok(None);
    }

    // Recursion guards MUST run before classification or reading stdin.
    if env::var_os(UPSTREAM_ENV).is_some_and(|v| v == "1") {
        return Err(format!(
            "refusing recursive structured-tools shim dispatch for {raw_stem:?}: an upstream language server or wrapper re-invoked the shim inside {}",
            shim_dir.display()
        )
        .into());
    }
    let depth = env::var(SHIM_DEPTH_ENV)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    if depth >= MAX_SHIM_DEPTH {
        return Err(format!(
            "refusing recursive structured-tools shim passthrough for {raw_stem:?}: shim depth limit ({MAX_SHIM_DEPTH}) exceeded"
        )
        .into());
    }

    let manifest = read_manifest_if_present(&shim_dir)?.ok_or_else(|| {
        format!(
            "shim {raw_stem:?} was invoked from {}, but manifest {} is missing; run `structured-tools shim sync` to rebuild shims",
            shim_dir.display(),
            manifest_path(&shim_dir).display()
        )
    })?;
    let Some((launcher, entry)) = manifest.lookup(raw_stem) else {
        return Err(format!(
            "executable {raw_stem:?} in {} is not registered in {}; run `structured-tools shim status` or `structured-tools shim add {raw_stem}`",
            shim_dir.display(),
            manifest_path(&shim_dir).display()
        )
        .into());
    };

    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let user_reg = Registry::load_user_only(Env::system())?;
    let spec = user_reg.server_spec(&entry.server);

    let use_mux = match spec {
        Some(spec) if spec.enabled => {
            let class = classify_spec(spec);
            should_multiplex(
                &spec.name,
                &class,
                &args,
                std::io::stdin().is_terminal(),
                env::var_os("STRUCTURED_TOOLS_PASSTHROUGH").as_deref(),
            )
        }
        _ => false, // Server removed or disabled: fall back to safe passthrough.
    };

    if use_mux {
        mux::proxy_shim(entry.server.clone(), launcher.to_owned(), args)?;
        return Ok(Some(ExitCode::SUCCESS));
    }

    let target = user_reg
        .resolve_passthrough_executable(Some(&entry.server), launcher)
        .map_err(|e| e.context(format!("cannot find real executable for shim {launcher:?}")))?;
    let code = run_passthrough(&target, &args, &shim_dir, depth + 1)?;
    Ok(Some(code))
}

fn invoked_from_shim_dir(arg0: &OsStr, shim_dir: &Path) -> bool {
    #[cfg(windows)]
    {
        if let Ok(exe) = env::current_exe()
            && let Some(parent) = exe.parent()
            && same_dir_path(parent, shim_dir)
        {
            return true;
        }
        let p = Path::new(arg0);
        if let Some(parent) = p.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            let cwd = env::current_dir().unwrap_or_default();
            let resolved = if parent.is_absolute() {
                parent.to_path_buf()
            } else {
                cwd.join(parent)
            };
            if same_dir_path(&resolved, shim_dir) {
                return true;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        let has_slash = arg0.as_bytes().contains(&b'/');
        if has_slash {
            let p = Path::new(arg0);
            if let Some(parent) = p.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                let cwd = env::current_dir().unwrap_or_default();
                let resolved = if parent.is_absolute() {
                    parent.to_path_buf()
                } else {
                    cwd.join(parent)
                };
                return same_dir_path(&resolved, shim_dir);
            }
            return false;
        }
        // Bare argv[0]: mirror PATH lookup semantics (including relative PATH entries).
        let Some(path_var) = env::var_os("PATH") else {
            return false;
        };
        let cwd = env::current_dir().unwrap_or_default();
        let name = match arg0.to_str() {
            Some(s) => s,
            None => return false,
        };
        for entry in env::split_paths(&path_var) {
            let dir = if entry.as_os_str().is_empty() {
                cwd.clone()
            } else if entry.is_absolute() {
                entry
            } else {
                cwd.join(entry)
            };
            if let Some(found) = resolve_in_dir(&dir, name) {
                return found
                    .parent()
                    .is_some_and(|parent| same_dir_path(parent, shim_dir));
            }
        }
        false
    }
}

fn run_passthrough(
    target: &Path,
    args: &[OsString],
    shim_dir: &Path,
    next_depth: u32,
) -> Result<ExitCode> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cmd = Command::new(target);
    cmd.args(args)
        .env_remove(INTERNAL_BROKER_ENV)
        .env(SHIM_DEPTH_ENV, next_depth.to_string())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let orig_path = env::var_os("PATH");
    if orig_path.is_some() {
        match sanitize_child_path(orig_path.as_deref(), Some(shim_dir), &cwd) {
            Some(clean) => {
                cmd.env("PATH", clean);
            }
            None => {
                cmd.env_remove("PATH");
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(Error::from(err).context(format!("executing {}", target.display())))
    }
    #[cfg(windows)]
    {
        let status = cmd
            .status()
            .map_err(|e| Error::from(e).context(format!("executing {}", target.display())))?;
        if let Some(code) = status.code() {
            std::process::exit(code);
        }
        Ok(ExitCode::FAILURE)
    }
}

// --- Ownership, Installation & Replacement ---

#[derive(Debug)]
enum OwnershipState {
    Missing,
    Owned { stale: bool },
    Conflict(String),
}

struct ExeFingerprint {
    exe: PathBuf,
    exe_str: String,
    sha256: Option<String>,
}

impl ExeFingerprint {
    fn current() -> Result<Self> {
        let exe = normalize_abs(&env::current_exe()?)?;
        let exe_str = simplified(&exe).to_string_lossy().into_owned();
        #[cfg(windows)]
        let sha256 = Some(sha256_file(&exe)?);
        #[cfg(not(windows))]
        let sha256 = None;
        Ok(Self {
            exe,
            exe_str,
            sha256,
        })
    }
}

fn verify_ownership(
    dir: &Path,
    name: &str,
    entry: &ShimEntry,
    fp: &ExeFingerprint,
) -> Result<OwnershipState> {
    let dest = dir.join(shim_filename(name));
    let meta = match fs::symlink_metadata(&dest) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OwnershipState::Missing),
        Err(e) => return Err(Error::from(e).context(format!("inspecting {}", dest.display()))),
    };
    #[cfg(unix)]
    {
        if !meta.file_type().is_symlink() {
            return Ok(OwnershipState::Conflict(format!(
                "{} is not a symlink (expected managed shim)",
                dest.display()
            )));
        }
        let link_target = fs::read_link(&dest)
            .map_err(|e| Error::from(e).context(format!("reading symlink {}", dest.display())))?;
        let resolved_link = if link_target.is_absolute() {
            link_target.clone()
        } else {
            dir.join(&link_target)
        };
        let matches_recorded = same_file_target(&resolved_link, Path::new(&entry.source_exe));
        let matches_current = same_file_target(&resolved_link, &fp.exe);
        if !matches_recorded && !matches_current {
            return Ok(OwnershipState::Conflict(format!(
                "{} points to {}, not structured-tools",
                dest.display(),
                link_target.display()
            )));
        }
        let stale =
            !matches_current || entry.source_exe != fp.exe_str || entry.source_version != VERSION;
        Ok(OwnershipState::Owned { stale })
    }
    #[cfg(windows)]
    {
        if !meta.file_type().is_file() {
            return Ok(OwnershipState::Conflict(format!(
                "{} is not a regular file (directory, symlink, or reparse point)",
                dest.display()
            )));
        }
        let dest_sha = sha256_file(&dest)?;
        let cur_sha = fp.sha256.as_deref().unwrap_or("");
        let matches_recorded = entry.sha256.as_deref() == Some(dest_sha.as_str());
        let matches_current = dest_sha == cur_sha;
        if !matches_recorded && !matches_current {
            return Ok(OwnershipState::Conflict(format!(
                "{} digest does not match recorded shim or current structured-tools binary",
                dest.display()
            )));
        }
        let stale = !matches_current
            || entry.source_exe != fp.exe_str
            || entry.source_version != VERSION
            || entry.sha256.as_deref() != Some(cur_sha);
        Ok(OwnershipState::Owned { stale })
    }
}

#[cfg(unix)]
fn same_file_target(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(na), Ok(nb)) = (normalize_abs(a), normalize_abs(b))
        && na == nb
    {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        return ca == cb;
    }
    false
}

/// Install a brand-new shim using a no-clobber operation so concurrent unmanaged files
/// are never overwritten.
fn install_new_shim_noclobber(dir: &Path, name: &str, fp: &ExeFingerprint) -> Result<ShimKind> {
    let dest = dir.join(shim_filename(name));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&fp.exe, &dest).map_err(|e| {
            Error::from(e).context(format!("creating shim symlink {}", dest.display()))
        })?;
        Ok(ShimKind::Symlink)
    }
    #[cfg(windows)]
    {
        match fs::hard_link(&fp.exe, &dest) {
            Ok(()) => return Ok(ShimKind::Hardlink),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(format!(
                    "refusing to overwrite existing unmanaged file {}",
                    dest.display()
                )
                .into());
            }
            Err(_) => {}
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| {
                Error::from(e).context(format!("creating shim file {}", dest.display()))
            })?;
        let copy_res = (|| -> Result<()> {
            let mut src = File::open(&fp.exe)?;
            std::io::copy(&mut src, &mut out)?;
            out.sync_all()?;
            Ok(())
        })();
        drop(out);
        if let Err(err) = copy_res {
            let _ = fs::remove_file(&dest);
            return Err(err.context(format!("copying shim to {}", dest.display())));
        }
        Ok(ShimKind::Copy)
    }
}

/// Replace an already-verified owned shim via same-directory staging + direct rename.
fn replace_owned_shim(dir: &Path, name: &str, fp: &ExeFingerprint) -> Result<ShimKind> {
    let dest = dir.join(shim_filename(name));
    let staged = dir.join(format!(
        ".structured-tools-stage-{}-{name}.tmp",
        unique_nonce()
    ));
    let kind = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&fp.exe, &staged).map_err(|e| {
                Error::from(e).context(format!("staging symlink {}", staged.display()))
            })?;
            ShimKind::Symlink
        }
        #[cfg(windows)]
        {
            if fs::hard_link(&fp.exe, &staged).is_ok() {
                ShimKind::Hardlink
            } else {
                let copy_res = fs::copy(&fp.exe, &staged);
                if let Err(e) = copy_res {
                    let _ = fs::remove_file(&staged);
                    return Err(Error::from(e).context(format!("staging {}", staged.display())));
                }
                ShimKind::Copy
            }
        }
    };
    if let Err(e) = fs::rename(&staged, &dest) {
        let _ = fs::remove_file(&staged);
        let hint = if cfg!(windows) {
            " (close editors or running shims holding this executable and retry)"
        } else {
            ""
        };
        return Err(Error::from(e).context(format!("replacing {}{hint}", dest.display())));
    }
    Ok(kind)
}

fn make_entry(server: &str, origin: ShimOrigin, kind: ShimKind, fp: &ExeFingerprint) -> ShimEntry {
    ShimEntry {
        server: server.to_owned(),
        origin,
        kind,
        source_exe: fp.exe_str.clone(),
        source_version: VERSION.to_owned(),
        sha256: fp.sha256.clone(),
    }
}

// --- CLI Commands ---

pub fn run_cli(args: &[OsString]) -> Result<()> {
    let sub = args.first().and_then(|s| s.to_str());
    match sub {
        None | Some("--help") | Some("-h") => {
            print_help();
            Ok(())
        }
        Some("dir") => {
            ensure!(args.len() == 1, "unexpected arguments to `shim dir`");
            let dir = require_shim_dir()?;
            println!("{}", simplified(&dir).display());
            Ok(())
        }
        Some("status") => {
            ensure!(args.len() == 1, "unexpected arguments to `shim status`");
            cmd_status()
        }
        Some("add") => cmd_add(&args[1..]),
        Some("remove") => cmd_remove(&args[1..]),
        Some("sync") => cmd_sync(&args[1..]),
        Some(other) => Err(format!(
            "unknown shim subcommand {other:?}; run `structured-tools shim --help`"
        )
        .into()),
    }
}

fn print_help() {
    println!(
        "structured-tools shim <COMMAND>\n\
Manage PATH shims for transparent LSP multiplexing.\n\n\
Commands:\n  \
dir                         Print the shim directory path\n  \
status                      Show PATH order, mise hints, and managed shim health\n  \
add <SERVER>...             Install or promote manual shims for configured servers\n  \
remove <SERVER>... | --all  Remove managed shims\n  \
sync [--prune] [--dry-run]  Create/refresh shims for discovered eligible LSPs"
    );
}

fn resolve_server_for_add<'a>(reg: &'a Registry, raw: &str) -> Result<(&'a ServerSpec, String)> {
    let key = reg.canonical_name(raw).or_else(|| {
        let low = raw.to_ascii_lowercase();
        reg.server_specs()
            .values()
            .find(|s| {
                s.command.first().is_some_and(|c| {
                    exe_stem(Path::new(c))
                        .unwrap_or(c)
                        .eq_ignore_ascii_case(&low)
                })
            })
            .map(|s| s.name.as_str())
    });
    let Some(server_key) = key else {
        return Err(format!(
            "unknown language server {raw:?}; define it under \"servers\" in user config.json first so structured-tools knows its LSP invocation"
        )
        .into());
    };
    let spec = reg.server_spec(server_key).unwrap();
    ensure!(
        spec.enabled,
        "language server {server_key:?} is disabled in user config"
    );
    let prog = spec
        .command
        .first()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("server {server_key:?} has an empty command"))?;
    ensure!(
        Path::new(prog).components().count() == 1,
        "server {server_key:?} uses explicit path {prog:?}; configure your editor with `structured-tools lsp -- {prog}` instead of a PATH shim"
    );
    let shim_name = validate_shim_name(prog)?;
    Ok((spec, shim_name))
}

fn cmd_add(args: &[OsString]) -> Result<()> {
    ensure!(
        !args.is_empty(),
        "usage: structured-tools shim add <SERVER>..."
    );
    let dir = require_shim_dir()?;
    let reg = Registry::load_user_only(Env::system())?;
    let fp = ExeFingerprint::current()?;
    let _lock = acquire_dir_lock(&dir)?;
    let mut manifest = read_manifest_if_present(&dir)?.unwrap_or_default();

    for raw_arg in args {
        let raw = raw_arg.to_str().ok_or("invalid UTF-8 server name")?;
        let (spec, shim_name) = resolve_server_for_add(&reg, raw)?;

        // Reject missing targets to avoid dead shims that suppress editor download fallbacks.
        let target = match reg.discover_server_for_sync(spec) {
            DiscoveryOutcome::Found(path, _) => path,
            DiscoveryOutcome::NotFound(msg) => {
                return Err(format!(
                    "cannot add shim {shim_name:?}: {msg} (install the server first so the shim does not shadow editor fallback)"
                )
                .into());
            }
            DiscoveryOutcome::Indeterminate(err) => return Err(err),
        };

        let existing = manifest
            .lookup(&shim_name)
            .map(|(k, v)| (k.to_owned(), v.clone()));
        match existing {
            Some((existing_key, existing_entry)) => {
                ensure!(
                    existing_entry.server == spec.name,
                    "shim {existing_key:?} is already mapped to server {:?} (conflicts with {:?})",
                    existing_entry.server,
                    spec.name
                );
                match verify_ownership(&dir, &existing_key, &existing_entry, &fp)? {
                    OwnershipState::Conflict(reason) => {
                        return Err(format!("conflict for {existing_key:?}: {reason}").into());
                    }
                    OwnershipState::Missing => {
                        let kind = install_new_shim_noclobber(&dir, &existing_key, &fp)?;
                        manifest.shims.insert(
                            existing_key.clone(),
                            make_entry(&spec.name, ShimOrigin::Manual, kind, &fp),
                        );
                        write_manifest_atomic(&dir, &manifest)?;
                        println!(
                            "repaired {existing_key} (manual) -> {}",
                            simplified(&target).display()
                        );
                    }
                    OwnershipState::Owned { stale } => {
                        let kind = if stale {
                            replace_owned_shim(&dir, &existing_key, &fp)?
                        } else {
                            existing_entry.kind
                        };
                        let promoted = existing_entry.origin != ShimOrigin::Manual;
                        manifest.shims.insert(
                            existing_key.clone(),
                            make_entry(&spec.name, ShimOrigin::Manual, kind, &fp),
                        );
                        write_manifest_atomic(&dir, &manifest)?;
                        let verb = if stale {
                            "updated"
                        } else if promoted {
                            "promoted"
                        } else {
                            "unchanged"
                        };
                        println!(
                            "{verb} {existing_key} (manual) -> {}",
                            simplified(&target).display()
                        );
                    }
                }
            }
            None => {
                let dest = dir.join(shim_filename(&shim_name));
                ensure!(
                    fs::symlink_metadata(&dest).is_err(),
                    "refusing to overwrite unmanaged file {}",
                    dest.display()
                );
                // Publish ownership metadata before exposing new shim (rollback on failure).
                let tentative_kind = if cfg!(unix) {
                    ShimKind::Symlink
                } else {
                    ShimKind::Hardlink
                };
                manifest.shims.insert(
                    shim_name.clone(),
                    make_entry(&spec.name, ShimOrigin::Manual, tentative_kind, &fp),
                );
                write_manifest_atomic(&dir, &manifest)?;
                match install_new_shim_noclobber(&dir, &shim_name, &fp) {
                    Ok(actual_kind) => {
                        if actual_kind != tentative_kind {
                            manifest.shims.insert(
                                shim_name.clone(),
                                make_entry(&spec.name, ShimOrigin::Manual, actual_kind, &fp),
                            );
                            write_manifest_atomic(&dir, &manifest)?;
                        }
                        println!(
                            "added {shim_name} (manual) -> {}",
                            simplified(&target).display()
                        );
                    }
                    Err(err) => {
                        manifest.shims.remove(&shim_name);
                        let _ = write_manifest_atomic(&dir, &manifest);
                        return Err(err);
                    }
                }
            }
        }
    }
    Ok(())
}

fn cmd_remove(args: &[OsString]) -> Result<()> {
    ensure!(
        !args.is_empty(),
        "usage: structured-tools shim remove <SERVER>... | --all"
    );
    let remove_all = args.len() == 1 && args[0] == "--all";
    if !remove_all {
        ensure!(
            !args.iter().any(|a| a == "--all"),
            "`--all` cannot be combined with individual shim names"
        );
    }

    let dir = require_shim_dir()?;
    let fp = ExeFingerprint::current()?;
    let _lock = acquire_dir_lock(&dir)?;
    let mut manifest = read_manifest_if_present(&dir)?.unwrap_or_default();
    let reg = Registry::load_user_only(Env::system()).ok();

    let keys: Vec<String> = if remove_all {
        manifest.shims.keys().cloned().collect()
    } else {
        let mut out = Vec::new();
        for raw_arg in args {
            let raw = raw_arg.to_str().ok_or("invalid UTF-8 shim name")?;
            let found = manifest
                .lookup(raw)
                .map(|(k, _)| k.to_owned())
                .or_else(|| {
                    // Match by stored canonical server name in manifest.
                    manifest
                        .shims
                        .iter()
                        .find(|(_, e)| e.server.eq_ignore_ascii_case(raw))
                        .map(|(k, _)| k.clone())
                })
                .or_else(|| {
                    // Match by registry alias -> server -> manifest key.
                    let reg = reg.as_ref()?;
                    let canon = reg.canonical_name(raw)?;
                    manifest
                        .shims
                        .iter()
                        .find(|(_, e)| e.server == canon)
                        .map(|(k, _)| k.clone())
                });
            let Some(k) = found else {
                return Err(format!("managed shim {raw:?} is not installed").into());
            };
            if !out.contains(&k) {
                out.push(k);
            }
        }
        out
    };

    if keys.is_empty() {
        println!("no managed shims installed");
        return Ok(());
    }

    for key in keys {
        let entry = manifest.shims.get(&key).unwrap().clone();
        match verify_ownership(&dir, &key, &entry, &fp)? {
            OwnershipState::Conflict(reason) => {
                return Err(format!(
                    "refusing to remove {key:?}: {reason} (remove or inspect manually)"
                )
                .into());
            }
            OwnershipState::Owned { .. } => {
                let dest = dir.join(shim_filename(&key));
                fs::remove_file(&dest)
                    .map_err(|e| Error::from(e).context(format!("removing {}", dest.display())))?;
            }
            OwnershipState::Missing => {}
        }
        // Remove manifest entry only after verified file removal.
        manifest.shims.remove(&key);
        write_manifest_atomic(&dir, &manifest)?;
        println!("removed {key}");
    }
    Ok(())
}

#[derive(Debug)]
enum SyncOp {
    Add {
        shim_name: String,
        server: String,
        target: PathBuf,
    },
    Repair {
        shim_name: String,
        server: String,
        origin: ShimOrigin,
        target: PathBuf,
    },
    Update {
        shim_name: String,
        server: String,
        origin: ShimOrigin,
        target: Option<PathBuf>,
    },
    Prune {
        shim_name: String,
    },
    Conflict {
        shim_name: String,
        reason: String,
    },
    SkipIndeterminate {
        shim_name: String,
        reason: String,
    },
    Unchanged,
}

fn plan_sync(
    dir: &Path,
    manifest: &Manifest,
    reg: &Registry,
    fp: &ExeFingerprint,
    prune: bool,
) -> Result<Vec<SyncOp>> {
    let mut ops = Vec::new();
    let mut eligible_found: BTreeMap<String, (&ServerSpec, PathBuf)> = BTreeMap::new();
    let mut indeterminate: BTreeMap<String, String> = BTreeMap::new();

    for spec in reg.server_specs().values() {
        if !is_sync_eligible(spec) {
            continue;
        }
        let Ok(shim_name) = validate_shim_name(&spec.command[0]) else {
            continue;
        };
        match reg.discover_server_for_sync(spec) {
            DiscoveryOutcome::Found(path, source) => {
                if source == "vscode_ext" {
                    continue;
                }
                if let Some((prev_spec, _)) = eligible_found.get(&shim_name) {
                    if spec.priority > prev_spec.priority {
                        eligible_found.insert(shim_name, (spec, path));
                    }
                } else {
                    eligible_found.insert(shim_name, (spec, path));
                }
            }
            DiscoveryOutcome::NotFound(_) => {}
            DiscoveryOutcome::Indeterminate(err) => {
                indeterminate.insert(shim_name, err.to_string());
            }
        }
    }

    // 1. Check all existing manifest entries (both sync and manual).
    for (name, entry) in &manifest.shims {
        if let Some(reason) = indeterminate.get(name) {
            ops.push(SyncOp::SkipIndeterminate {
                shim_name: name.clone(),
                reason: reason.clone(),
            });
            continue;
        }

        let target = if let Some((_, p)) = eligible_found.get(name) {
            Some(p.clone())
        } else if let Some(spec) = reg.server_spec(&entry.server) {
            match reg.discover_server_for_sync(spec) {
                DiscoveryOutcome::Found(p, _) => Some(p),
                DiscoveryOutcome::NotFound(_) => None,
                DiscoveryOutcome::Indeterminate(err) => {
                    ops.push(SyncOp::SkipIndeterminate {
                        shim_name: name.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
            }
        } else {
            None
        };

        let should_prune =
            prune && entry.origin == ShimOrigin::Sync && (!eligible_found.contains_key(name));

        if should_prune {
            match verify_ownership(dir, name, entry, fp)? {
                OwnershipState::Conflict(reason) => ops.push(SyncOp::Conflict {
                    shim_name: name.clone(),
                    reason,
                }),
                OwnershipState::Owned { .. } | OwnershipState::Missing => {
                    ops.push(SyncOp::Prune {
                        shim_name: name.clone(),
                    });
                }
            }
            continue;
        }

        match verify_ownership(dir, name, entry, fp)? {
            OwnershipState::Conflict(reason) => ops.push(SyncOp::Conflict {
                shim_name: name.clone(),
                reason,
            }),
            OwnershipState::Missing => {
                if let Some(target) = target {
                    ops.push(SyncOp::Repair {
                        shim_name: name.clone(),
                        server: entry.server.clone(),
                        origin: entry.origin,
                        target,
                    });
                } else {
                    ops.push(SyncOp::Unchanged);
                }
            }
            OwnershipState::Owned { stale: true } => ops.push(SyncOp::Update {
                shim_name: name.clone(),
                server: entry.server.clone(),
                origin: entry.origin,
                target,
            }),
            OwnershipState::Owned { stale: false } => ops.push(SyncOp::Unchanged),
        }
    }

    // 2. Plan additions for newly discovered eligible servers not yet in manifest.
    for (shim_name, (spec, target)) in &eligible_found {
        if manifest.lookup(shim_name).is_some() {
            continue;
        }
        let dest = dir.join(shim_filename(shim_name));
        if fs::symlink_metadata(&dest).is_ok() {
            ops.push(SyncOp::Conflict {
                shim_name: shim_name.clone(),
                reason: format!("unmanaged file already exists at {}", dest.display()),
            });
            continue;
        }
        ops.push(SyncOp::Add {
            shim_name: shim_name.clone(),
            server: spec.name.clone(),
            target: target.clone(),
        });
    }

    Ok(ops)
}

fn cmd_sync(args: &[OsString]) -> Result<()> {
    let mut prune = false;
    let mut dry_run = false;
    for arg in args {
        match arg.to_str() {
            Some("--prune") => prune = true,
            Some("--dry-run") => dry_run = true,
            _ => {
                return Err(format!(
                    "unknown argument {arg:?} to `shim sync` (supported: --prune, --dry-run)"
                )
                .into());
            }
        }
    }

    let dir = require_shim_dir()?;
    let reg = Registry::load_user_only(Env::system())?;
    let fp = ExeFingerprint::current()?;

    if dry_run {
        let manifest = read_manifest_if_present(&dir)?.unwrap_or_default();
        let ops = plan_sync(&dir, &manifest, &reg, &fp, prune)?;
        print_sync_dry_run(&dir, &ops);
        return Ok(());
    }

    let _lock = acquire_dir_lock(&dir)?;
    let mut manifest = read_manifest_if_present(&dir)?.unwrap_or_default();
    let ops = plan_sync(&dir, &manifest, &reg, &fp, prune)?;

    let (mut added, mut updated, mut pruned, mut unchanged, mut conflicts) = (0usize, 0, 0, 0, 0);
    for op in ops {
        match op {
            SyncOp::Add {
                shim_name,
                server,
                target,
            } => {
                let tentative_kind = if cfg!(unix) {
                    ShimKind::Symlink
                } else {
                    ShimKind::Hardlink
                };
                manifest.shims.insert(
                    shim_name.clone(),
                    make_entry(&server, ShimOrigin::Sync, tentative_kind, &fp),
                );
                write_manifest_atomic(&dir, &manifest)?;
                match install_new_shim_noclobber(&dir, &shim_name, &fp) {
                    Ok(actual_kind) => {
                        if actual_kind != tentative_kind {
                            manifest.shims.insert(
                                shim_name.clone(),
                                make_entry(&server, ShimOrigin::Sync, actual_kind, &fp),
                            );
                            write_manifest_atomic(&dir, &manifest)?;
                        }
                        println!("+ {shim_name} -> {}", simplified(&target).display());
                        added += 1;
                    }
                    Err(err) => {
                        manifest.shims.remove(&shim_name);
                        let _ = write_manifest_atomic(&dir, &manifest);
                        eprintln!("! {shim_name}: {err}");
                        conflicts += 1;
                    }
                }
            }
            SyncOp::Repair {
                shim_name,
                server,
                origin,
                target,
            } => match install_new_shim_noclobber(&dir, &shim_name, &fp) {
                Ok(kind) => {
                    manifest
                        .shims
                        .insert(shim_name.clone(), make_entry(&server, origin, kind, &fp));
                    write_manifest_atomic(&dir, &manifest)?;
                    println!(
                        "~ {shim_name} (repaired) -> {}",
                        simplified(&target).display()
                    );
                    updated += 1;
                }
                Err(err) => {
                    eprintln!("! {shim_name}: {err}");
                    conflicts += 1;
                }
            },
            SyncOp::Update {
                shim_name,
                server,
                origin,
                target,
            } => match replace_owned_shim(&dir, &shim_name, &fp) {
                Ok(kind) => {
                    manifest
                        .shims
                        .insert(shim_name.clone(), make_entry(&server, origin, kind, &fp));
                    write_manifest_atomic(&dir, &manifest)?;
                    let suffix = target
                        .as_deref()
                        .map(|t| format!(" -> {}", simplified(t).display()))
                        .unwrap_or_default();
                    println!("~ {shim_name} (updated){suffix}");
                    updated += 1;
                }
                Err(err) => {
                    eprintln!("! {shim_name}: {err}");
                    conflicts += 1;
                }
            },
            SyncOp::Prune { shim_name } => {
                let dest = dir.join(shim_filename(&shim_name));
                match fs::remove_file(&dest) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        eprintln!("! {shim_name}: failed to prune: {e}");
                        conflicts += 1;
                        continue;
                    }
                }
                manifest.shims.remove(&shim_name);
                write_manifest_atomic(&dir, &manifest)?;
                println!("- {shim_name} (pruned)");
                pruned += 1;
            }
            SyncOp::Conflict { shim_name, reason } => {
                eprintln!("! {shim_name}: conflict ({reason})");
                conflicts += 1;
            }
            SyncOp::SkipIndeterminate { shim_name, reason } => {
                eprintln!("? {shim_name}: skipped ({reason})");
            }
            SyncOp::Unchanged => unchanged += 1,
        }
    }

    println!(
        "shim sync complete: {added} added, {updated} updated, {pruned} pruned, {unchanged} unchanged, {conflicts} conflicts"
    );
    if path_position(&dir, env::var_os("PATH").as_deref()).is_none() {
        println!(
            "hint: prepend {} to PATH so editors discover shims automatically",
            simplified(&dir).display()
        );
    }
    ensure!(
        conflicts == 0,
        "shim sync finished with {conflicts} conflict(s)"
    );
    Ok(())
}

fn print_sync_dry_run(dir: &Path, ops: &[SyncOp]) {
    println!(
        "dry-run snapshot for {} (no files modified):",
        simplified(dir).display()
    );
    let mut changes = 0usize;
    for op in ops {
        match op {
            SyncOp::Add {
                shim_name, target, ..
            } => {
                println!("  + {shim_name} -> {}", simplified(target).display());
                changes += 1;
            }
            SyncOp::Repair {
                shim_name, target, ..
            } => {
                println!(
                    "  ~ {shim_name} (repair) -> {}",
                    simplified(target).display()
                );
                changes += 1;
            }
            SyncOp::Update { shim_name, .. } => {
                println!("  ~ {shim_name} (update)");
                changes += 1;
            }
            SyncOp::Prune { shim_name } => {
                println!("  - {shim_name} (prune)");
                changes += 1;
            }
            SyncOp::Conflict { shim_name, reason } => {
                println!("  ! {shim_name} (conflict: {reason})");
                changes += 1;
            }
            SyncOp::SkipIndeterminate { shim_name, reason } => {
                println!("  ? {shim_name} (indeterminate: {reason})");
            }
            SyncOp::Unchanged => {}
        }
    }
    if changes == 0 {
        println!("  (no changes)");
    }
}

fn cmd_status() -> Result<()> {
    let dir = require_shim_dir()?;
    let reg = Registry::load_user_only(Env::system())?;
    let fp = ExeFingerprint::current()?;
    let path_var = env::var_os("PATH");
    let shim_pos = path_position(&dir, path_var.as_deref());

    println!("Shim directory: {}", simplified(&dir).display());
    match shim_pos {
        Some(pos) => println!("PATH status:    present (entry #{})", pos + 1),
        None => println!(
            "PATH status:    NOT on PATH (prepend {} before your tool manager / LSP bin dirs)",
            simplified(&dir).display()
        ),
    }

    // Best-effort mise hints.
    let home = user_home();
    let mise_shims = mise_shims_dirs(home.as_deref());
    let existing_mise_shims: Vec<&PathBuf> = mise_shims.iter().filter(|d| d.is_dir()).collect();
    if let Some(ms) = existing_mise_shims.first() {
        let ms_pos = path_position(ms, path_var.as_deref());
        let order_note = match (shim_pos, ms_pos) {
            (Some(s), Some(m)) if s < m => "ok (structured-tools shims precede mise shims)",
            (Some(_), Some(_)) => {
                "WARNING (mise shims appear before structured-tools shims on PATH)"
            }
            (Some(_), None) => "ok (mise shims not on PATH)",
            (None, _) => "add structured-tools shim dir before mise shims on PATH",
        };
        println!(
            "mise shims:     {} — {order_note}",
            simplified(ms).display()
        );
        let pinned = reg.extra_paths().iter().any(|p| same_dir_path(p, ms));
        if has_mise_installs_on_path(path_var.as_deref(), home.as_deref()) && !pinned {
            println!(
                "mise hint:      activated mise installs detected on PATH; pin \"extra_paths\": [\"{}\"] in user config.json so GUI editors and activated shells share one LSP session",
                simplified(ms).display()
            );
        }
    }

    let manifest = match read_manifest_if_present(&dir) {
        Ok(Some(m)) => m,
        Ok(None) => {
            println!(
                "Managed shims:  none (run `structured-tools shim sync` or `shim add <SERVER>`)"
            );
            return Ok(());
        }
        Err(err) => {
            println!("Manifest error: {err}");
            return Err(err);
        }
    };

    if manifest.shims.is_empty() {
        println!("Managed shims:  none");
        return Ok(());
    }

    println!("\nManaged shims ({}):", manifest.shims.len());
    for (name, entry) in &manifest.shims {
        let mut states = Vec::new();
        match verify_ownership(&dir, name, entry, &fp)? {
            OwnershipState::Missing => states.push("missing-shim"),
            OwnershipState::Conflict(ref reason) => {
                states.push("conflict");
                eprintln!("  conflict detail ({name}): {reason}");
            }
            OwnershipState::Owned { stale: true } => states.push("stale"),
            OwnershipState::Owned { stale: false } => {}
        }

        let target_display = match reg.server_spec(&entry.server) {
            None => {
                states.push("unconfigured-server");
                "(server not in config)".to_owned()
            }
            Some(spec) if !spec.enabled => {
                states.push("disabled");
                "(disabled)".to_owned()
            }
            Some(spec) => match reg.discover_server_for_sync(spec) {
                DiscoveryOutcome::Found(p, _) => simplified(&p).display().to_string(),
                DiscoveryOutcome::NotFound(_) => {
                    states.push("missing-target");
                    "(missing target)".to_owned()
                }
                DiscoveryOutcome::Indeterminate(e) => {
                    states.push("indeterminate");
                    format!("(error: {e})")
                }
            },
        };

        if let Some(shadow) = find_shadowing_path_entry(name, &dir, path_var.as_deref()) {
            states.push("shadowed");
            println!(
                "  {name:<26} {:<6} [{}] -> {} (shadowed by {})",
                entry.origin.as_str(),
                states.join(", "),
                target_display,
                simplified(&shadow).display()
            );
            continue;
        }

        let state_str = if states.is_empty() {
            "ok".to_owned()
        } else {
            states.join(", ")
        };
        println!(
            "  {name:<26} {:<6} [{state_str}] -> {target_display}",
            entry.origin.as_str()
        );
    }
    Ok(())
}

fn path_position(target_dir: &Path, path_var: Option<&OsStr>) -> Option<usize> {
    let path_var = path_var?;
    let cwd = env::current_dir().unwrap_or_default();
    for (idx, entry) in env::split_paths(path_var).enumerate() {
        let resolved = if entry.as_os_str().is_empty() {
            cwd.clone()
        } else if entry.is_absolute() {
            entry
        } else {
            cwd.join(entry)
        };
        if same_dir_path(&resolved, target_dir) {
            return Some(idx);
        }
    }
    None
}

fn find_shadowing_path_entry(
    name: &str,
    shim_dir: &Path,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let path_var = path_var?;
    let cwd = env::current_dir().unwrap_or_default();
    for entry in env::split_paths(path_var) {
        let resolved = if entry.as_os_str().is_empty() {
            cwd.clone()
        } else if entry.is_absolute() {
            entry
        } else {
            cwd.join(entry)
        };
        if same_dir_path(&resolved, shim_dir) {
            return None;
        }
        if let Some(found) = resolve_in_dir(&resolved, name)
            && !is_forbidden_shim_target(&found, Some(shim_dir))
        {
            return Some(found);
        }
    }
    None
}

fn has_mise_installs_on_path(path_var: Option<&OsStr>, home: Option<&Path>) -> bool {
    let Some(path_var) = path_var else {
        return false;
    };
    let mut roots = Vec::new();
    for var in ["MISE_INSTALLS_DIR", "MISE_INSTALL_STORE_DIR"] {
        if let Some(v) = env::var_os(var).filter(|v| !v.is_empty()) {
            roots.push(PathBuf::from(v));
        }
    }
    if let Some(data) = env::var_os("MISE_DATA_DIR").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(data).join("installs"));
    }
    if let Some(home) = home {
        #[cfg(windows)]
        roots.push(
            home.join("AppData")
                .join("Local")
                .join("mise")
                .join("installs"),
        );
        #[cfg(not(windows))]
        roots.push(
            home.join(".local")
                .join("share")
                .join("mise")
                .join("installs"),
        );
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(local).join("mise").join("installs"));
    }
    #[cfg(not(windows))]
    if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(xdg).join("mise").join("installs"));
    }

    for entry in env::split_paths(path_var) {
        let entry_low = simplified(&entry).to_string_lossy().to_ascii_lowercase();
        for root in &roots {
            let root_low = simplified(root).to_string_lossy().to_ascii_lowercase();
            if !root_low.is_empty() && entry_low.starts_with(&root_low) {
                return true;
            }
        }
        // Fallback heuristic if mise config relocated installs outside default env vars.
        if entry.components().any(|c| {
            matches!(c, Component::Normal(s) if s.to_string_lossy().eq_ignore_ascii_case("mise"))
        }) && entry.components().any(|c| {
            matches!(c, Component::Normal(s) if s.to_string_lossy().eq_ignore_ascii_case("installs"))
        }) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Role;

    fn spec(name: &str, command: &[&str]) -> ServerSpec {
        ServerSpec {
            name: name.to_owned(),
            command: command.iter().map(|s| (*s).to_owned()).collect(),
            languages: BTreeMap::new(),
            root_markers: vec![],
            require_marker: false,
            role: Role::Primary,
            priority: 100,
            initialization_options: None,
            enabled: true,
            vscode_extensions: &[],
            aliases: &[],
        }
    }

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn validates_shim_names_strictly() {
        assert_eq!(
            validate_shim_name("rust-analyzer").unwrap(),
            "rust-analyzer"
        );
        assert_eq!(validate_shim_name("foo.bar").unwrap(), "foo.bar");
        #[cfg(windows)]
        assert_eq!(validate_shim_name("kotlin-lsp.EXE").unwrap(), "kotlin-lsp");
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "dir/bin",
            r"dir\bin",
            "foo:bar",
            "CON",
            "nul.exe",
            "LPT1",
            "trailing.",
            "trailing ",
            " leading",
            "node",
            "python3",
            "mise",
            "structured-tools",
        ] {
            assert!(validate_shim_name(bad).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn classifier_handles_dedicated_transport_subcommand_and_fallback() {
        let ra = spec("rust-analyzer", &["rust-analyzer"]);
        let ra_cls = classify_spec(&ra);
        assert_eq!(ra_cls, InvocationClass::Dedicated);
        assert!(should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&[]),
            false,
            None
        ));
        assert!(should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&["--log-file", "x"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&["--version"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&["--print-config-schema"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&["analysis-stats", "."]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&["--"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&[]),
            true,
            None
        ));
        assert!(!should_multiplex(
            "rust-analyzer",
            &ra_cls,
            &os_args(&[]),
            false,
            Some(OsStr::new("1"))
        ));

        let clangd = spec("clangd", &["clangd"]);
        let clangd_cls = classify_spec(&clangd);
        assert!(should_multiplex(
            "clangd",
            &clangd_cls,
            &os_args(&["--background-index"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "clangd",
            &clangd_cls,
            &os_args(&["--check=main.cpp"]),
            false,
            None
        ));

        let gopls = spec("gopls", &["gopls"]);
        let gopls_cls = classify_spec(&gopls);
        assert!(should_multiplex(
            "gopls",
            &gopls_cls,
            &os_args(&[]),
            false,
            None
        ));
        assert!(should_multiplex(
            "gopls",
            &gopls_cls,
            &os_args(&["serve"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "gopls",
            &gopls_cls,
            &os_args(&["serve", "-listen=:37374"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "gopls",
            &gopls_cls,
            &os_args(&["serve", "-remote=auto"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "gopls",
            &gopls_cls,
            &os_args(&["version"]),
            false,
            None
        ));

        let ts = spec(
            "typescript-language-server",
            &["typescript-language-server", "--stdio"],
        );
        let ts_cls = classify_spec(&ts);
        assert!(should_multiplex(
            "typescript-language-server",
            &ts_cls,
            &os_args(&["--stdio"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "typescript-language-server",
            &ts_cls,
            &os_args(&[]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "typescript-language-server",
            &ts_cls,
            &os_args(&["--stdio=false"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "typescript-language-server",
            &ts_cls,
            &os_args(&["--stdio", "--version"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "typescript-language-server",
            &ts_cls,
            &os_args(&["--stdio", "--socket=9999"]),
            false,
            None
        ));

        let ruff = spec("ruff", &["ruff", "server"]);
        let ruff_cls = classify_spec(&ruff);
        assert!(should_multiplex(
            "ruff",
            &ruff_cls,
            &os_args(&["server"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "ruff",
            &ruff_cls,
            &os_args(&["check", "-"]),
            false,
            None
        ));

        let taplo = spec("taplo", &["taplo", "lsp", "stdio"]);
        let taplo_cls = classify_spec(&taplo);
        assert!(should_multiplex(
            "taplo",
            &taplo_cls,
            &os_args(&["lsp", "stdio"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "taplo",
            &taplo_cls,
            &os_args(&["lsp", "tcp"]),
            false,
            None
        ));

        let sql = spec(
            "sql-language-server",
            &["sql-language-server", "up", "--method", "stdio"],
        );
        let sql_cls = classify_spec(&sql);
        assert!(should_multiplex(
            "sql-language-server",
            &sql_cls,
            &os_args(&["up", "--method", "stdio"]),
            false,
            None
        ));
        assert!(should_multiplex(
            "sql-language-server",
            &sql_cls,
            &os_args(&["up", "--method=stdio"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "sql-language-server",
            &sql_cls,
            &os_args(&["up", "--method", "node-ipc"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "sql-language-server",
            &sql_cls,
            &os_args(&["up", "--method", "stdio", "--method", "socket"]),
            false,
            None
        ));

        let fortls = spec("fortls", &["fortls", "--lowercase_intrinsics"]);
        let fortls_cls = classify_spec(&fortls);
        assert_eq!(
            fortls_cls,
            InvocationClass::ExactFallback(vec!["--lowercase_intrinsics".into()])
        );
        assert!(should_multiplex(
            "fortls",
            &fortls_cls,
            &os_args(&["--lowercase_intrinsics"]),
            false,
            None
        ));
        assert!(!should_multiplex(
            "fortls",
            &fortls_cls,
            &os_args(&["--other"]),
            false,
            None
        ));
    }

    #[test]
    fn sync_eligibility_is_conservative() {
        assert!(is_sync_eligible(&spec("rust-analyzer", &["rust-analyzer"])));
        assert!(is_sync_eligible(&spec(
            "kotlin-lsp",
            &["kotlin-lsp", "--stdio"]
        )));
        assert!(is_sync_eligible(&spec("marksman", &["marksman", "server"])));
        assert!(is_sync_eligible(&spec(
            "terraform-ls",
            &["terraform-ls", "serve"]
        )));
        assert!(!is_sync_eligible(&spec("ruff", &["ruff", "server"])));
        assert!(!is_sync_eligible(&spec("biome", &["biome", "lsp-proxy"])));
        assert!(!is_sync_eligible(&spec(
            "dart",
            &["dart", "language-server", "--protocol=lsp"]
        )));
        assert!(!is_sync_eligible(&spec("solc", &["solc", "--lsp"])));
        assert!(!is_sync_eligible(&spec(
            "fortls",
            &["fortls", "--lowercase_intrinsics"]
        )));
        assert!(!is_sync_eligible(&spec(
            "custom",
            &["node", "server.js", "--stdio"]
        )));
    }

    #[test]
    fn shim_dir_rejects_relative_override() {
        assert!(shim_dir_from_env(Some(OsStr::new("relative/shims")), None, None, None).is_err());
    }
}
