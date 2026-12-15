use crate::{Error, Result};
use process_wrap::tokio as pw;
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, BufRead, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};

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
        let enc = result.and_then(|r| r["capabilities"]["positionEncoding"].as_str());
        enc.and_then(|s| Self::parse(s).ok()).unwrap_or_default()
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
    fn offset_inner(self, text: &str, pos: &Value, clamp: bool) -> Option<usize> {
        let line = usize::try_from(pos["line"].as_u64()?).ok()?;
        let mut units = usize::try_from(pos["character"].as_u64()?).ok()?;
        let (mut off, mut cur) = (0, 0);
        for seg in text.split_inclusive('\n').take(line) {
            off += seg.len();
            cur += 1;
        }
        let bad = !clamp && line > 0 && off == text.len() && !text.ends_with('\n') && units > 0;
        if cur < line || bad {
            return clamp.then_some(text.len());
        }
        for ch in text[off..].chars().take_while(|&c| c != '\r' && c != '\n') {
            if units == 0 {
                break;
            }
            units = units.checked_sub(match self {
                Self::Utf8 => ch.len_utf8(),
                Self::Utf16 => ch.len_utf16(),
                Self::Utf32 => 1,
            })?;
            off += ch.len_utf8();
        }
        Some(off)
    }
    pub fn position(self, text: &str, offset: usize) -> Option<Value> {
        let pre = text.is_char_boundary(offset).then(|| &text[..offset])?;
        let line = pre.bytes().filter(|&b| b == b'\n').count();
        let tail = pre.rsplit('\n').next().unwrap_or("");
        let ch = match self {
            Self::Utf8 => tail.len(),
            Self::Utf16 => tail.encode_utf16().count(),
            Self::Utf32 => tail.chars().count(),
        };
        Some(json!({"line": line, "character": ch}))
    }
    pub fn convert_position(self, text: &str, pos: &Value, to: Self) -> Option<Value> {
        self.convert_inner(text, pos, to, false)
    }
    fn convert_inner(self, text: &str, pos: &Value, to: Self, clamp: bool) -> Option<Value> {
        let off = self.offset_inner(text, pos, clamp)?;
        let same = self == to;
        same.then(|| pos.clone()).or_else(|| to.position(text, off))
    }
    pub fn convert_range_clamped(self, text: &str, range: &Value, to: Self) -> Option<Value> {
        let start = self.convert_inner(text, &range["start"], to, true)?;
        let end = self.convert_inner(text, &range["end"], to, true)?;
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
pub(crate) fn disp(p: &Path) -> std::path::Display<'_> {
    simplified(p).display()
}
pub(crate) fn canon(path: &Path, verb: &str) -> Result<PathBuf> {
    path.canonicalize()
        .map_err(|e| Error::from(e).context(format!("{verb} {}", disp(path))))
}
pub fn is_truly_relative(path: &Path) -> bool {
    path.is_relative()
        && !path.has_root()
        && !matches!(path.components().next(), Some(Component::Prefix(_)))
}
pub fn normalize_abs(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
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
}
pub fn path_starts_with(child: &Path, parent: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut c = simplified(child).components();
        simplified(parent).components().all(|p| {
            let ps = p.as_os_str().to_string_lossy();
            c.next()
                .is_some_and(|x| x.as_os_str().to_string_lossy().eq_ignore_ascii_case(&ps))
        })
    }
    #[cfg(not(windows))]
    child.starts_with(parent)
}

fn local_file_rest(uri: &str) -> Option<&str> {
    let head = uri.get(..7)?;
    let (host, raw) = head
        .eq_ignore_ascii_case("file://")
        .then(|| &uri[7..])?
        .split_once('/')?;
    let local = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    (local && !raw.starts_with('/')).then_some(raw)
}
pub fn file_uri(path: &Path) -> Result<String> {
    let path = simplified(path);
    let err = || format!("invalid file path: {}", path.display());
    ensure!(path.is_absolute(), "{}", err());
    let mut uri = String::from("file://");
    #[cfg(windows)]
    let rest = {
        let s = path.to_str().ok_or_else(err)?;
        let b = s.as_bytes();
        let ok = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':');
        ensure!(ok, "{}", err());
        let _ = write!(uri, "/{}:", (b[0] as char).to_ascii_lowercase());
        s[2..].replace('\\', "/")
    };
    #[cfg(windows)]
    let bytes = rest.as_bytes();
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"/-_.~:!'()*+,;=$&@".contains(&b) {
            uri.push(b as char);
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    Ok(uri)
}
pub fn file_path(uri: &str) -> Option<PathBuf> {
    let bytes = local_file_rest(uri.split(['?', '#']).next()?)?.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + 1);
    #[cfg(unix)]
    out.push(b'/');
    let mut it = bytes.iter().copied();
    while let Some(b) = it.next() {
        let b = if b == b'%' {
            let h = |c| (c as char).to_digit(16).map(|d| d as u8);
            (h(it.next()?)? << 4) | h(it.next()?)?
        } else {
            b
        };
        if b == 0 {
            return None;
        }
        out.push(b);
    }
    #[cfg(windows)]
    {
        let s = String::from_utf8(out).ok()?;
        let b = s.as_bytes();
        let ok = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':');
        match ok.then_some(b.get(2))? {
            None => Some(PathBuf::from(format!("{s}\\"))),
            Some(&b'/') => Some(PathBuf::from(s.replace('/', "\\"))),
            _ => None,
        }
    }
    #[cfg(unix)]
    Some(PathBuf::from(
        <OsString as std::os::unix::ffi::OsStringExt>::from_vec(out),
    ))
}
pub fn uri_key(uri: &str) -> String {
    let c = file_path(uri).and_then(|p| p.canonicalize().ok());
    c.and_then(|p| file_uri(&p).ok())
        .unwrap_or_else(|| normalize_drive(uri))
}
fn normalize_drive(uri: &str) -> String {
    #[cfg(windows)]
    if let Some(rest) = local_file_rest(uri)
        && let Some(d) = rest.chars().next().filter(char::is_ascii_alphabetic)
        && let Some(p) = [":", "%3A", "%3a"]
            .iter()
            .find_map(|k| rest[1..].strip_prefix(k))
    {
        return format!("file:///{}:{p}", d.to_ascii_lowercase());
    }
    uri.to_owned()
}
pub fn project_file(root: &Path, path: &Path) -> Result<PathBuf> {
    let c = canon(path, "resolving")?;
    let (dc, dr, ok) = (disp(&c), disp(root), path_starts_with(&c, root));
    ensure!(ok, "path {dc} is outside project root {dr}");
    ensure!(c.is_file(), "expected a file, got directory {dc}");
    let len = c.metadata()?.len();
    ensure!(len <= MAX_SOURCE_BYTES, "source file exceeds 4 MiB");
    Ok(c)
}
pub fn uri_path(root: &Path, uri: &str) -> Result<PathBuf> {
    let p = file_path(uri).ok_or_else(|| format!("expected local file URI, got {uri:?}"))?;
    project_file(root, &p)
}
pub fn discover_project_root(
    p: &Path,
    ws: &[PathBuf],
    home: Option<&Path>,
    fallback: Option<&Path>,
) -> Result<PathBuf> {
    let c = canon(
        p.is_file().then(|| p.parent()).flatten().unwrap_or(p),
        "resolving",
    )?;
    ensure!(c.is_dir(), "project root must be a directory: {}", disp(&c));
    let home = home.and_then(|h| h.canonicalize().ok());
    let find = |name: &str, file: bool| {
        let has = |a: &&Path| {
            let m = simplified(a).join(name);
            if file { m.is_file() } else { m.exists() }
        };
        let a = c
            .ancestors()
            .find(has)
            .filter(|&a| home.as_deref() != Some(a))?;
        Some(a.to_path_buf())
    };
    let ws_hit = ws.iter().filter(|r| path_starts_with(&c, r));
    let client = || ws_hit.max_by_key(|r| r.components().count()).cloned();
    let found = find(".git", false)
        .or_else(client)
        .or_else(|| find(".structured-tools.json", true))
        .or_else(|| {
            fallback
                .filter(|root| path_starts_with(&c, root))
                .map(Path::to_path_buf)
        });
    Ok(found.unwrap_or(c))
}
pub fn initialize(root: &Path, init_options: Option<&Value>) -> Result<Value> {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let f = json!({"uri": file_uri(root)?, "name": name});
    let mut p = json!({"processId": std::process::id(), "rootUri": f["uri"], "workspaceFolders": [f], "capabilities": {
        "experimental": {"serverStatusNotification": true}, "general": {"positionEncodings": ["utf-16"]},
        "workspace": {"workspaceFolders": true, "configuration": true, "didChangeWatchedFiles": {"dynamicRegistration": false}},
        "textDocument": {"documentSymbol": {"hierarchicalDocumentSymbolSupport": true}, "diagnostic": {},
            "publishDiagnostics": {"versionSupport": true}, "callHierarchy": {}, "typeHierarchy": {}, "typeDefinition": {},
            "codeAction": {"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["", "quickfix", "refactor", "source"]}}}}
    }});
    if let Some(opts) = init_options {
        p["initializationOptions"] = opts.clone();
    }
    Ok(p)
}

pub struct Child(Box<dyn pw::ChildWrapper>);
impl Child {
    pub fn id(&self) -> Option<u32> {
        self.0.id()
    }
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.0.stdin().take()
    }
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.0.stdout().take()
    }
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.0.stderr().take()
    }
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        self.0.wait().await
    }
    pub fn kill_tree(&mut self) {
        #[cfg(unix)]
        if self.0.id().is_none() {
            return;
        }
        let _ = self.0.start_kill();
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        self.kill_tree();
    }
}
pub fn same_dir_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    let eq = |x: &Path, y: &Path| {
        simplified(x)
            .to_string_lossy()
            .eq_ignore_ascii_case(&simplified(y).to_string_lossy())
    };
    #[cfg(not(windows))]
    let eq = |x: &Path, y: &Path| x == y;
    eq(&normalize_abs(a), &normalize_abs(b))
        || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if eq(&x, &y))
}
pub fn sanitize_child_path(p: Option<&OsStr>, shim: Option<&Path>, cwd: &Path) -> Option<OsString> {
    let orig = p?;
    let Some(shim) = shim else {
        return Some(orig.to_os_string());
    };
    let keep = |e: &PathBuf| !same_dir_path(&simplified(cwd).join(e), shim);
    let kept: Vec<_> = std::env::split_paths(orig).filter(keep).collect();
    (!kept.is_empty()).then(|| std::env::join_paths(kept).ok())?
}
pub fn spawn(
    root: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Child> {
    let cwd = simplified(root);
    let mut cmd = pw::CommandWrap::with_new(program, |c| {
        c.args(args).current_dir(cwd);
        c.env_remove(INTERNAL_BROKER_ENV).env(UPSTREAM_ENV, "1");
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        c.stderr(Stdio::piped());
        if let Some(orig) = std::env::var_os("PATH") {
            let shim = crate::shim::shim_dir().ok().flatten();
            match sanitize_child_path(Some(&orig), shim.as_deref(), cwd) {
                Some(clean) => c.env("PATH", clean),
                None => c.env_remove("PATH"),
            };
        }
    });
    #[cfg(windows)]
    cmd.wrap(pw::CreationFlags(0x0800_0000)).wrap(pw::JobObject);
    #[cfg(unix)]
    cmd.wrap(pw::ProcessGroup::leader());
    #[cfg(target_os = "linux")]
    cmd.wrap(pw::PropagateThreadDeath::new(9)?);
    cmd.wrap(pw::KillOnDrop);
    let ctx = || format!("starting {}", program.display());
    let child = cmd.spawn().map_err(|e| Error::from(e).context(ctx()))?;
    Ok(Child(child))
}

fn parse_header(line: &str, length: &mut Option<usize>) -> Result<Option<usize>> {
    if line == "\r\n" || line == "\n" {
        let n = length.ok_or("missing Content-Length")?;
        ensure!(n <= MAX_FRAME_BYTES, "LSP frame exceeds 16 MiB");
        return Ok(Some(n));
    }
    if let Some((name, n)) = line.split_once(':')
        && name.eq_ignore_ascii_case("Content-Length")
    {
        ensure!(length.is_none(), "duplicate Content-Length header");
        let n = n.trim();
        let ok = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        ensure!(ok, "invalid Content-Length");
        *length = Some(n.parse()?);
    }
    Ok(None)
}
pub async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let (mut len, mut headers, mut line) = (None, reader.take(8192), String::new());
    let eof = "language server closed stdout or sent oversized headers";
    let n = loop {
        line.clear();
        ensure!(headers.read_line(&mut line).await? > 0, "{eof}");
        if let Some(n) = parse_header(&line, &mut len)? {
            break n;
        }
    };
    let mut body = vec![0; n];
    reader.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}
pub fn read_frame_bytes_sync(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let (mut len, mut headers, mut line) = (None, input.by_ref().take(8192), String::new());
    let n = loop {
        line.clear();
        let k = headers.read_line(&mut line)?;
        ensure!(k > 0, "missing initialize frame");
        if let Some(n) = parse_header(&line, &mut len)? {
            break n;
        }
    };
    let mut body = vec![0; n];
    input.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn frames_parse_and_reject_invalid() {
        let raw = "Content-Type: x\r\ncontent-length: 6\r\n\r\n\"🦀\"Content-Length: 2\n\n{}";
        let mut ok = raw.as_bytes();
        assert_eq!(read_frame(&mut ok).await.unwrap(), "🦀");
        assert_eq!(read_frame(&mut ok).await.unwrap(), json!({}));
        for bad in [
            "\r\n{}",
            "Content-Length: -1\r\n\r\n{}",
            "Content-Length: +2\r\n\r\n{}",
            "Content-Length: 3\r\n\r\n{}",
            "Content-Length: 2\r\n\r\n{]",
            "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
        ] {
            assert!(read_frame(&mut bad.as_bytes()).await.is_err(), "{bad:?}");
        }
        let mut big = &b"Content-Length: 16777217\r\n\r\n"[..];
        let err = read_frame(&mut big).await.unwrap_err().to_string();
        assert!(err.contains("exceeds"));
    }
    #[test]
    fn position_encoding_and_uris() {
        use PositionEncoding::{Utf8, Utf16, Utf32};
        let p = |l: u64, c: u64| json!({"line": l, "character": c});
        let (t, r) = ("x\r\n🦀 fn", json!({"start": p(0, 1), "end": p(0, 2)}));
        assert_eq!(Utf16.convert_position(t, &p(1, 3), Utf8), Some(p(1, 5)));
        assert_eq!(Utf16.convert_position(t, &p(1, 3), Utf32), Some(p(1, 2)));
        assert!(Utf16.convert_position("🦀", &p(0, 1), Utf16).is_none());
        assert!(Utf16.convert_range_clamped("🦀", &r, Utf16).is_none());
        assert!(Utf16.position(t, 4).is_none() && Utf16.offset_clamped("", &p(1, 0)) == Some(0));
        assert_eq!(Utf16.offset(t, &p(0, u32::MAX as u64)), Some(1));
        for (e, s, l, c, cl, x) in [
            (Utf16, "🦀", 0, 1, false, None),
            (Utf8, "🦀", 0, 2, true, None),
            (Utf16, "fn f() {}", 1, 0, false, Some(9)),
            (Utf16, "fn f() {}", 1, 1, false, None),
            (Utf16, "fn f() {}", 99, 0, true, Some(9)),
            (Utf16, "a\r\n🦀b", 2, 0, false, Some(8)),
            (Utf16, "a\n", 1, 0, false, Some(2)),
            (Utf16, "a\n", 2, 0, false, None),
            (Utf16, "", 1, 0, false, None),
        ] {
            assert_eq!(e.offset_inner(s, &p(l, c), cl), x);
        }
        let raw = [r"C:\my p\🦀\a.rs", "/my p/🦀/a.rs"][!cfg!(windows) as usize];
        let (s, u) = (Path::new(raw), file_uri(Path::new(raw)).unwrap());
        assert!(u.contains("my%20p/%F0%9F%A6%80/a.rs") && file_path(&u).unwrap() == s);
        for bad in ["https://x/a.rs", "file://r/a.rs", "file:////r/a.rs"] {
            assert!(file_path(bad).is_none());
        }
        #[cfg(windows)]
        {
            let (fp, p2) = (|u| file_path(u).unwrap(), Path::new);
            assert_eq!(fp("file:///C%3A/a%20b/l%69b.rs"), p2(r"C:\a b\lib.rs"));
            assert!(
                fp("file:///C:") == p2(r"C:\") && simplified(p2(r"\\?\C:\foo")) == p2(r"C:\foo")
            );
            let d = normalize_drive("FILE://LOCALHOST/C%3A/a.rs");
            assert_eq!(d, "file:///c:/a.rs");
            assert!(!is_truly_relative(p2("/a")) && !is_truly_relative(p2("C:a")));
            assert!(is_truly_relative(p2("a/b")));
        }
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn attaches_windows_job_object() {
        let cmd = Path::new("cmd.exe");
        let mut c = spawn(&std::env::temp_dir(), cmd, ["/c", "exit", "0"]).unwrap();
        assert!((&*c.0 as &dyn std::any::Any).is::<pw::JobObjectChild>());
        let _ = c.wait().await;
    }
}
