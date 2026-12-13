//! Core LSP primitives: paths, file URIs, position encodings, framing, and process trees.
//! Depends only on crate error types — no circular dependencies on registry, mux, or tools.
use crate::{Error, Result};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};
use tokio::process::Command;

pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;
pub const INTERNAL_BROKER_ENV: &str = "STRUCTURED_TOOLS_INTERNAL_BROKER";
pub const UPSTREAM_ENV: &str = "STRUCTURED_TOOLS_UPSTREAM";
pub const SHIM_DEPTH_ENV: &str = "STRUCTURED_TOOLS_SHIM_DEPTH";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl PositionEncoding {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "utf-8" => Ok(Self::Utf8),
            "utf-16" => Ok(Self::Utf16),
            "utf-32" => Ok(Self::Utf32),
            _ => Err(format!("unknown position encoding {s:?}").into()),
        }
    }

    pub fn from_capabilities(result: Option<&Value>) -> Self {
        result
            .and_then(|r| r["capabilities"]["positionEncoding"].as_str())
            .and_then(|s| Self::parse(s).ok())
            .unwrap_or(Self::Utf16)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
            Self::Utf32 => "utf-32",
        }
    }

    pub fn offset(self, text: &str, pos: &Value) -> Option<usize> {
        self.offset_inner(text, pos, false)
    }

    pub fn offset_clamped(self, text: &str, pos: &Value) -> Option<usize> {
        self.offset_inner(text, pos, true)
    }

    fn offset_inner(self, text: &str, pos: &Value, clamp_line: bool) -> Option<usize> {
        let line = usize::try_from(pos["line"].as_u64()?).ok()?;
        let mut units = usize::try_from(pos["character"].as_u64()?).ok()?;
        let mut offset = if line == 0 {
            0
        } else if let Some((idx, _)) = text.match_indices('\n').nth(line - 1) {
            idx + 1
        } else {
            if clamp_line {
                return Some(text.len());
            }
            let nl_count = text.bytes().filter(|&b| b == b'\n').count();
            return (!text.is_empty()
                && !text.ends_with('\n')
                && line == nl_count + 1
                && units == 0)
                .then_some(text.len());
        };
        for ch in text[offset..].chars() {
            if units == 0 {
                break;
            }
            if ch == '\r' || ch == '\n' {
                return Some(offset);
            }
            let step = match self {
                Self::Utf8 => ch.len_utf8(),
                Self::Utf16 => ch.len_utf16(),
                Self::Utf32 => 1,
            };
            units = units.checked_sub(step)?;
            offset += ch.len_utf8();
        }
        Some(offset)
    }

    /// Convert a byte offset into a line/character JSON position.
    /// Returns `None` if `offset` is out of bounds or not on a UTF-8 char boundary.
    pub fn position(self, text: &str, offset: usize) -> Option<Value> {
        if offset > text.len() || !text.is_char_boundary(offset) {
            return None;
        }
        let prefix = &text[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count();
        let tail = prefix.rsplit('\n').next().unwrap_or("");
        let character = match self {
            Self::Utf8 => tail.len(),
            Self::Utf16 => tail.encode_utf16().count(),
            Self::Utf32 => tail.chars().count(),
        };
        Some(json!({"line": line, "character": character}))
    }

    pub fn convert_position(self, text: &str, pos: &Value, to: Self) -> Option<Value> {
        self.convert_position_inner(text, pos, to, false)
    }

    fn convert_position_inner(
        self,
        text: &str,
        pos: &Value,
        to: Self,
        clamp: bool,
    ) -> Option<Value> {
        if self == to {
            return Some(pos.clone());
        }
        let off = self.offset_inner(text, pos, clamp)?;
        to.position(text, off)
    }

    pub fn convert_range_clamped(self, text: &str, range: &Value, to: Self) -> Option<Value> {
        if self == to {
            return Some(range.clone());
        }
        let start = self.convert_position_inner(text, &range["start"], to, true)?;
        let end = self.convert_position_inner(text, &range["end"], to, true)?;
        Some(json!({"start": start, "end": end}))
    }
}

pub fn simplified(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(s) = path.to_str()
        && let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Path::new(rest);
    }
    path
}

/// True only for genuine relative paths (excludes Windows drive-rooted `/foo` and `C:foo`).
pub fn is_truly_relative(path: &Path) -> bool {
    path.is_relative()
        && !path.has_root()
        && !matches!(path.components().next(), Some(Component::Prefix(_)))
}

fn push_percent_encoded(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'_'
                    | b'.'
                    | b'~'
                    | b':'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'@'
            )
        {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

pub fn file_uri(path: &Path) -> Result<String> {
    let path = simplified(path);
    ensure!(path.is_absolute(), "invalid file path: {}", path.display());
    let mut uri = String::from("file://");
    #[cfg(windows)]
    {
        let s = path
            .to_str()
            .ok_or_else(|| format!("invalid file path: {}", path.display()))?;
        let bytes = s.as_bytes();
        ensure!(
            bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':'),
            "invalid file path: {}",
            path.display()
        );
        uri.push('/');
        uri.push((bytes[0] as char).to_ascii_lowercase());
        uri.push(':');
        push_percent_encoded(&mut uri, s[2..].replace('\\', "/").as_bytes());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        push_percent_encoded(&mut uri, path.as_os_str().as_bytes());
    }
    Ok(uri)
}

pub fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("file://"))
        .map(|_| &uri[7..])?
        .split(['?', '#'])
        .next()?;
    let (host, raw) = rest.split_once('/')?;
    if (!host.is_empty() && !host.eq_ignore_ascii_case("localhost")) || raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() + 1);
    #[cfg(unix)]
    decoded.push(b'/');
    let mut i = 0;
    while i < bytes.len() {
        let b = if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)? as u8;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)? as u8;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            bytes[i - 1]
        };
        if b == 0 {
            return None;
        }
        decoded.push(b);
    }
    #[cfg(windows)]
    {
        let s = String::from_utf8(decoded).ok()?;
        let b = s.as_bytes();
        if !b.first().is_some_and(u8::is_ascii_alphabetic) || b.get(1) != Some(&b':') {
            return None;
        }
        if b.len() == 2 {
            return Some(PathBuf::from(format!("{s}\\")));
        }
        if b.get(2) != Some(&b'/') {
            return None;
        }
        Some(PathBuf::from(s.replace('/', "\\")))
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
    }
}

/// Canonicalize existing local paths so symlinks, junctions, and drive-letter spellings
/// map to the same document key while preserving wire URIs for editors.
pub fn uri_key(uri: &str) -> String {
    if let Some(path) = file_path(uri)
        && let Ok(path) = path.canonicalize()
        && let Ok(key) = file_uri(&path)
    {
        return key;
    }
    normalize_drive(uri)
}

fn normalize_drive(uri: &str) -> String {
    #[cfg(windows)]
    if let Some(rest) = uri.strip_prefix("file:///")
        && let Some(drive) = rest.chars().next().filter(char::is_ascii_alphabetic)
        && let Some(path) = rest[1..]
            .strip_prefix(':')
            .or_else(|| rest[1..].strip_prefix("%3A"))
            .or_else(|| rest[1..].strip_prefix("%3a"))
    {
        return format!("file:///{}:{path}", drive.to_ascii_lowercase());
    }
    uri.to_owned()
}

pub fn project_file(root: &Path, path: &Path) -> Result<PathBuf> {
    let canonical = path
        .canonicalize()
        .map_err(|e| Error::from(e).context(format!("resolving {}", simplified(path).display())))?;
    ensure!(
        canonical.starts_with(root),
        "path {} is outside project root {}",
        simplified(&canonical).display(),
        simplified(root).display()
    );
    ensure!(
        canonical.is_file(),
        "expected a file, got directory {}",
        simplified(&canonical).display()
    );
    ensure!(
        canonical.metadata()?.len() <= MAX_SOURCE_BYTES,
        "source file exceeds 4 MiB"
    );
    Ok(canonical)
}

pub fn uri_path(root: &Path, uri: &str) -> Result<PathBuf> {
    let path = file_path(uri).ok_or_else(|| format!("expected local file URI, got {uri:?}"))?;
    project_file(root, &path)
}

/// Canonical project root for a starting directory (or file's parent).
/// Shared between global MCP routing and `structured-tools lsp` so both hit the same broker.
pub fn discover_project_root(
    start: &Path,
    client_roots: &[PathBuf],
    home: Option<&Path>,
) -> Result<PathBuf> {
    let dir = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };
    let canonical = dir
        .canonicalize()
        .map_err(|e| Error::from(e).context(format!("resolving {}", simplified(dir).display())))?;
    ensure!(
        canonical.is_dir(),
        "project root must be a directory: {}",
        simplified(&canonical).display()
    );

    let canonical_home = home.and_then(|h| h.canonicalize().ok());
    let deepest_client = client_roots
        .iter()
        .filter(|r| canonical.starts_with(r))
        .max_by_key(|r| r.components().count());

    // 1. Nearest `.git` (handles both repos and linked worktrees), avoiding dotfiles-in-$HOME.
    //    Keep identical behavior with `structured-tools lsp` so both hit the same broker.
    if let Some(git) = canonical
        .ancestors()
        .find(|p| simplified(p).join(".git").exists())
        && canonical_home.as_deref() != Some(git)
    {
        return Ok(git.to_path_buf());
    }

    // 2. Longest matching MCP client root.
    if let Some(client) = deepest_client {
        return Ok(client.clone());
    }

    // 3. Nearest `.structured-tools.json`.
    if let Some(cfg) = canonical
        .ancestors()
        .find(|p| simplified(p).join(".structured-tools.json").is_file())
        && canonical_home.as_deref() != Some(cfg)
    {
        return Ok(cfg.to_path_buf());
    }

    // 4. Fallback to the canonical starting directory itself.
    Ok(canonical)
}

pub fn initialize(root: &Path, init_options: Option<&Value>) -> Result<Value> {
    let folder = json!({
        "uri": file_uri(root)?,
        "name": root.file_name().unwrap_or_default().to_string_lossy()
    });
    let mut params = json!({
        "processId": std::process::id(),
        "rootUri": folder["uri"],
        "workspaceFolders": [folder],
        "capabilities": {
            "experimental": {"serverStatusNotification": true},
            "workspace": {
                "workspaceFolders": true,
                "configuration": true,
                "didChangeWatchedFiles": {"dynamicRegistration": false}
            },
            "textDocument": {
                "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                "diagnostic": {},
                "publishDiagnostics": {"versionSupport": true},
                "callHierarchy": {},
                "typeHierarchy": {},
                "typeDefinition": {},
                "codeAction": {"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["", "quickfix", "refactor", "source"]}}}
            },
            "general": {"positionEncodings": ["utf-16"]}
        }
    });
    if let Some(opts) = init_options {
        params["initializationOptions"] = opts.clone();
    }
    Ok(params)
}

pub struct Child {
    pub inner: tokio::process::Child,
    #[cfg(windows)]
    job: Option<win_job::Job>,
    #[cfg(unix)]
    pgid: Option<libc::pid_t>,
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::ptr;

    pub(super) struct Job(*mut c_void);
    // SAFETY: A Windows Job Object handle may be closed from any thread.
    unsafe impl Send for Job {}

    #[repr(C)]
    struct ExtendedLimit {
        _times: [i64; 2],
        limit_flags: u32,
        _working_set: [usize; 2],
        _active: u32,
        _affinity: usize,
        _classes: [u32; 2],
        _io: [u64; 6],
        _mem: [usize; 4],
    }

    unsafe extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: u32,
            info: *const c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub(super) fn attach(process: *mut c_void) -> Option<Job> {
        unsafe {
            let job = CreateJobObjectW(ptr::null_mut(), ptr::null());
            if job.is_null() {
                return None;
            }
            let job = Job(job);
            let mut info: ExtendedLimit = std::mem::zeroed();
            info.limit_flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            let ok = SetInformationJobObject(
                job.0,
                9, // JobObjectExtendedLimitInformation
                (&raw const info).cast(),
                size_of::<ExtendedLimit>() as u32,
            ) != 0
                && AssignProcessToJobObject(job.0, process) != 0;
            ok.then_some(job)
        }
    }
}

impl Child {
    pub fn kill_tree(&mut self) {
        #[cfg(windows)]
        let _ = self.job.take();
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
        }
        let _ = self.inner.start_kill();
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

/// Compare two directory paths for equality (case-insensitive on Windows),
/// checking both normalized paths and canonical targets to handle symlinks and junctions.
pub fn same_dir_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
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
        out
    };
    let eq = |x: &Path, y: &Path| {
        #[cfg(windows)]
        {
            simplified(x)
                .to_string_lossy()
                .eq_ignore_ascii_case(&simplified(y).to_string_lossy())
        }
        #[cfg(not(windows))]
        {
            x == y
        }
    };
    let na = norm(a);
    let nb = norm(b);
    if eq(&na, &nb) {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        return eq(&ca, &cb);
    }
    false
}

/// Remove `shim_dir` (and any symlink/junction aliases of it) from `orig_path`
/// while preserving `OsString` entries, order, and originally-absent `PATH`.
/// Returns `None` when `PATH` was absent or when all entries were removed
/// (avoiding an empty `PATH=""`, which implies `.` on Unix).
pub fn sanitize_child_path(
    orig_path: Option<&std::ffi::OsStr>,
    shim_dir: Option<&Path>,
    child_cwd: &Path,
) -> Option<std::ffi::OsString> {
    let orig = orig_path?;
    let Some(shim_dir) = shim_dir else {
        return Some(orig.to_os_string());
    };
    let mut kept = Vec::new();
    for entry in std::env::split_paths(orig) {
        if entry.as_os_str().is_empty() {
            // Empty PATH component represents CWD on Unix; only drop it if CWD itself is shim_dir.
            if !same_dir_path(child_cwd, shim_dir) {
                kept.push(entry);
            }
            continue;
        }
        let resolved = if entry.is_absolute() {
            entry.clone()
        } else {
            simplified(child_cwd).join(&entry)
        };
        if !same_dir_path(&resolved, shim_dir) {
            kept.push(entry);
        }
    }
    if kept.is_empty() {
        return None;
    }
    std::env::join_paths(kept).ok()
}

pub fn spawn(
    root: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> Result<Child> {
    let cwd = simplified(root);
    let mut std_cmd = std::process::Command::new(program);
    std_cmd
        .args(args)
        .current_dir(cwd)
        .env_remove(INTERNAL_BROKER_ENV)
        .env(UPSTREAM_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let orig_path = std::env::var_os("PATH");
    if orig_path.is_some() {
        let shim_dir = crate::shim::shim_dir().ok().flatten();
        match sanitize_child_path(orig_path.as_deref(), shim_dir.as_deref(), cwd) {
            Some(clean) => {
                std_cmd.env("PATH", clean);
            }
            None => {
                std_cmd.env_remove("PATH");
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        std_cmd.process_group(0);
        #[cfg(target_os = "linux")]
        unsafe {
            std_cmd.pre_exec(|| {
                libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0usize,
                    0usize,
                    0usize,
                );
                Ok(())
            });
        }
    }
    let mut cmd = Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let inner = cmd
        .spawn()
        .map_err(|e| Error::from(e).context(format!("starting {}", program.display())))?;
    #[cfg(windows)]
    let job = inner.raw_handle().and_then(win_job::attach);
    #[cfg(unix)]
    let pgid = inner.id().map(|pid| pid as libc::pid_t);
    Ok(Child {
        inner,
        #[cfg(windows)]
        job,
        #[cfg(unix)]
        pgid,
    })
}

fn parse_content_length(line: &str, length: &mut Option<usize>) -> Result<()> {
    if let Some((name, n)) = line.split_once(':')
        && name.eq_ignore_ascii_case("Content-Length")
    {
        ensure!(length.is_none(), "duplicate Content-Length header");
        *length = Some(n.trim().parse::<usize>()?);
    }
    Ok(())
}

pub async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let mut length = None;
    let mut headers = reader.take(8192);
    loop {
        let mut line = String::new();
        ensure!(
            headers.read_line(&mut line).await? > 0,
            "language server closed stdout or sent oversized headers"
        );
        if line == "\r\n" || line == "\n" {
            break;
        }
        parse_content_length(&line, &mut length)?;
    }
    let n = length.ok_or("missing Content-Length")?;
    ensure!(n <= MAX_FRAME_BYTES, "LSP frame exceeds 16 MiB");
    let mut body = vec![0; n];
    reader.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

pub fn read_frame_bytes_sync(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut length = None;
    let mut headers = input.by_ref().take(8192);
    loop {
        let mut line = String::new();
        ensure!(
            headers.read_line(&mut line)? > 0,
            "missing initialize frame"
        );
        if line == "\r\n" || line == "\n" {
            break;
        }
        parse_content_length(&line, &mut length)?;
    }
    let n = length.ok_or("missing Content-Length")?;
    ensure!(n <= MAX_FRAME_BYTES, "LSP frame exceeds 16 MiB");
    let mut body = vec![0; n];
    input.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_use_byte_lengths_and_reject_duplicates() {
        let mut input = "Content-Type: application/json\r\ncontent-length: 6\r\n\r\n\"🦀\"Content-Length: 2\n\n{}".as_bytes();
        assert_eq!(read_frame(&mut input).await.unwrap(), "🦀");
        assert_eq!(read_frame(&mut input).await.unwrap(), json!({}));
        assert!(input.is_empty());

        let mut dup = b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}".as_slice();
        assert!(read_frame(&mut dup).await.is_err());
    }

    #[tokio::test]
    async fn rejects_invalid_lengths_and_incomplete_frames() {
        for frame in [
            "\r\n{}",
            "Content-Length: -1\r\n\r\n{}",
            "Content-Length: 3\r\n\r\n{}",
            "Content-Length: 2\r\n\r\n{]",
        ] {
            assert!(
                read_frame(&mut frame.as_bytes()).await.is_err(),
                "{frame:?}"
            );
        }
        let mut oversized = b"Content-Length: 16777217\r\n\r\n".as_slice();
        let error = read_frame(&mut oversized).await.unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn position_encoding_conversions_check_char_boundaries() {
        let text = "x\r\n🦀 fn";
        let utf16 = json!({"line": 1, "character": 3});
        assert_eq!(
            PositionEncoding::Utf16.convert_position(text, &utf16, PositionEncoding::Utf8),
            Some(json!({"line": 1, "character": 5}))
        );
        assert_eq!(
            PositionEncoding::Utf16.convert_position(text, &utf16, PositionEncoding::Utf32),
            Some(json!({"line": 1, "character": 2}))
        );
        // Mid-emoji byte offset (inside 4-byte 🦀 at byte 3..7) must return None, not panic.
        assert_eq!(PositionEncoding::Utf16.position(text, 4), None);
        assert_eq!(
            PositionEncoding::Utf16.offset("🦀", &json!({"line": 0, "character": 1})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped("🦀", &json!({"line": 0, "character": 1})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf8.offset("🦀", &json!({"line": 0, "character": 1})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf8.offset_clamped("🦀", &json!({"line": 0, "character": 2})),
            None
        );
        // Past-EOL character clamps to line end before \r/\n or EOF per LSP 3.17.
        assert_eq!(
            PositionEncoding::Utf16.offset("🦀 fn", &json!({"line": 0, "character": u32::MAX})),
            Some("🦀 fn".len())
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(text, &json!({"line": 0, "character": u32::MAX})),
            Some(1)
        );
        assert_eq!(
            PositionEncoding::Utf16
                .offset_clamped("🦀 fn", &json!({"line": 0, "character": u32::MAX})),
            Some("🦀 fn".len())
        );
    }

    #[test]
    fn exclusive_eof_and_line_clamping_without_trailing_newline() {
        // Single-line file without trailing \n: line 1, char 0 is exclusive EOF.
        let one = "fn f() {}";
        assert_eq!(
            PositionEncoding::Utf16.offset(one, &json!({"line": 1, "character": 0})),
            Some(one.len())
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(one, &json!({"line": 1, "character": 1})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(one, &json!({"line": 2, "character": 0})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped(one, &json!({"line": 1, "character": 5})),
            Some(one.len())
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped(one, &json!({"line": 99, "character": 0})),
            Some(one.len())
        );

        // Multi-line file without trailing \n: line_count == 2 -> {line: 2, character: 0} is EOF.
        let two = "a\r\n🦀b";
        assert_eq!(
            PositionEncoding::Utf16.offset(two, &json!({"line": 0, "character": u32::MAX})),
            Some(1)
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(two, &json!({"line": 2, "character": 0})),
            Some(two.len())
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(two, &json!({"line": 2, "character": 1})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped(two, &json!({"line": 2, "character": 1})),
            Some(two.len())
        );

        // File WITH trailing \n: line 1 char 0 is EOF; line 2 char 0 is out of range for offset().
        let trailing = "a\n";
        assert_eq!(
            PositionEncoding::Utf16.offset(trailing, &json!({"line": 1, "character": 0})),
            Some(trailing.len())
        );
        assert_eq!(
            PositionEncoding::Utf16.offset(trailing, &json!({"line": 2, "character": 0})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped(trailing, &json!({"line": 2, "character": 0})),
            Some(trailing.len())
        );

        // Empty file: line 0 is valid, line 1 is out of range for offset() and clamped for offset_clamped().
        assert_eq!(
            PositionEncoding::Utf16.offset("", &json!({"line": 0, "character": 0})),
            Some(0)
        );
        assert_eq!(
            PositionEncoding::Utf16.offset("", &json!({"line": 1, "character": 0})),
            None
        );
        assert_eq!(
            PositionEncoding::Utf16.offset_clamped("", &json!({"line": 1, "character": 0})),
            Some(0)
        );
    }

    #[test]
    fn initialize_advertises_static_watched_files_capability() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let params = initialize(&root, None).unwrap();
        assert_eq!(
            params["capabilities"]["workspace"]["didChangeWatchedFiles"]["dynamicRegistration"],
            false
        );
    }

    #[test]
    fn discover_project_root_prefers_enclosing_git_even_with_nested_client_root() {
        let base =
            std::env::temp_dir().join(format!("structured-tools-lsp-{}", std::process::id()));
        let repo = base.join("repo");
        let sub = repo.join("backend");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let canon_repo = repo.canonicalize().unwrap();
        let canon_sub = sub.canonicalize().unwrap();
        assert_eq!(
            discover_project_root(&canon_sub, std::slice::from_ref(&canon_sub), None).unwrap(),
            canon_repo
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn file_uri_round_trips_and_rejects_non_local() {
        let sample = if cfg!(windows) {
            Path::new(r"C:\my project\🦀\lib.rs")
        } else {
            Path::new("/my project/🦀/lib.rs")
        };
        let uri = file_uri(sample).unwrap();
        assert!(uri.contains("my%20project/%F0%9F%A6%80/lib.rs"), "{uri}");
        assert_eq!(file_path(&uri).unwrap(), sample);
        assert!(file_path("https://example.com/lib.rs").is_none());
        assert!(file_path("file://remote/share/lib.rs").is_none());
        assert!(file_path("file:////remote/share/lib.rs").is_none());
        #[cfg(windows)]
        {
            assert_eq!(
                file_path("file:///C%3A/my%20project/l%69b.rs").unwrap(),
                Path::new(r"C:\my project\lib.rs")
            );
            assert_eq!(file_path("file:///C:").unwrap(), Path::new(r"C:\"));
            assert_eq!(simplified(Path::new(r"\\?\C:\foo")), Path::new(r"C:\foo"));
            assert_eq!(simplified(Path::new("//?/C:/foo")), Path::new("C:/foo"));
            assert!(!is_truly_relative(Path::new("/src/main.rs")));
            assert!(!is_truly_relative(Path::new("C:src/main.rs")));
            assert!(is_truly_relative(Path::new("src/main.rs")));
        }
    }

    #[test]
    fn sanitize_child_path_removes_shim_dir_and_preserves_order() {
        let base =
            std::env::temp_dir().join(format!("structured-tools-path-{}", std::process::id()));
        let shims = base.join("shims");
        let bin_a = base.join("bin-a");
        let bin_b = base.join("bin-b");
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::create_dir_all(&bin_a).unwrap();
        std::fs::create_dir_all(&bin_b).unwrap();

        // Preserves absent PATH.
        assert_eq!(sanitize_child_path(None, Some(&shims), &base), None);

        // Removes absolute and relative shim_dir entries while keeping order.
        let joined = std::env::join_paths([
            shims.as_path(),
            bin_a.as_path(),
            Path::new("shims"),
            bin_b.as_path(),
        ])
        .unwrap();
        let cleaned = sanitize_child_path(Some(joined.as_os_str()), Some(&shims), &base).unwrap();
        let dirs: Vec<PathBuf> = std::env::split_paths(&cleaned).collect();
        assert_eq!(dirs, vec![bin_a.clone(), bin_b.clone()]);

        // Returns None instead of empty PATH when all entries are removed.
        let only_shims = std::env::join_paths([shims.as_path()]).unwrap();
        assert_eq!(
            sanitize_child_path(Some(only_shims.as_os_str()), Some(&shims), &base),
            None
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn attaches_windows_job_object() {
        let mut child = spawn(
            &std::env::temp_dir(),
            Path::new("cmd.exe"),
            ["/c", "exit", "0"],
        )
        .unwrap();
        assert!(child.job.is_some());
        let _ = child.inner.wait().await;
    }
}
