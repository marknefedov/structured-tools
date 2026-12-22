//! Positions, file URIs and message framing.
use crate::{Error, Result};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};

const MAX_FRAME: usize = 256 << 20;

/// The unit a server counts columns in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl Encoding {
    pub fn parse(name: &str) -> Self {
        match name {
            "utf-8" => Self::Utf8,
            "utf-32" => Self::Utf32,
            _ => Self::Utf16,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
            Self::Utf32 => "utf-32",
        }
    }
    /// Byte offset of a column in one line. None for a stale position.
    pub fn byte(self, line: &str, column: usize) -> Option<usize> {
        let mut left = column;
        for (i, c) in line.char_indices() {
            if left == 0 {
                return Some(i);
            }
            left = left.checked_sub(self.width(c))?;
        }
        (left == 0).then_some(line.len())
    }
    pub fn column(self, line: &str, byte: usize) -> usize {
        let line = &line[..line.floor_char_boundary(byte)];
        line.chars().map(|c| self.width(c)).sum()
    }
    fn width(self, c: char) -> usize {
        match self {
            Self::Utf8 => c.len_utf8(),
            Self::Utf16 => c.len_utf16(),
            Self::Utf32 => 1,
        }
    }
}

/// Zero-based line and column of an LSP position.
pub fn position(p: &Value) -> Option<(usize, usize)> {
    let n = |key: &str| usize::try_from(p[key].as_u64()?).ok();
    Some((n("line")?, n("character")?))
}

/// The file and range of a Location or a LocationLink.
pub fn location(row: &Value) -> Option<(PathBuf, &Value)> {
    let link = row.get("targetUri").is_some();
    let (uri, range) = if link {
        ("targetUri", "targetSelectionRange")
    } else {
        ("uri", "range")
    };
    Some((path(row[uri].as_str()?)?, &row[range]))
}

pub fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Drop the Windows verbatim prefix, which many tools reject.
pub fn plain(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(s) = path.to_str()
        && let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Path::new(rest);
    }
    path
}

pub fn real(path: &Path) -> Result<PathBuf> {
    let full = path
        .canonicalize()
        .map_err(|e| Error::from(format!("{}: {e}", plain(path).display())))?;
    Ok(plain(&full).to_owned())
}

pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A path below the root with forward slashes.
pub fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?.to_str()?;
    Some(if cfg!(windows) {
        rel.replace('\\', "/")
    } else {
        rel.to_owned()
    })
}

pub fn uri(path: &Path) -> String {
    let text = plain(path).to_string_lossy();
    let mut out = String::from("file://");
    #[cfg(windows)]
    let text = format!("/{}", text.replace('\\', "/"));
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:!'()*+,;=$&@".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let raw = rest.strip_prefix("localhost").unwrap_or(rest).as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let mut digit = || (bytes.next()? as char).to_digit(16);
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        });
    }
    let text = String::from_utf8(out).ok()?;
    #[cfg(windows)]
    let text = {
        let text = text.strip_prefix('/').unwrap_or(&text).replace('/', "\\");
        let (drive, rest) = text.split_at_checked(1)?;
        format!("{}{rest}", drive.to_ascii_uppercase())
    };
    Some(PathBuf::from(text))
}

pub fn read_frame(input: &mut impl BufRead) -> Result<Option<Value>> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.by_ref().take(8192).read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let text = line.trim_end();
        if text.is_empty() {
            break;
        }
        if let Some((name, value)) = text.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length.ok_or("message without a length")?;
    ensure!(length <= MAX_FRAME, "message of {length} bytes");
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

pub fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = Vec::with_capacity(body.len() + 32);
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len());
    out
}

pub fn message(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_in_every_unit() {
        let line = "🦀 é.f()";
        for (unit, column) in [
            (Encoding::Utf8, 8),
            (Encoding::Utf16, 5),
            (Encoding::Utf32, 4),
        ] {
            assert_eq!(unit.byte(line, column), Some(8), "{unit:?}");
            assert_eq!(unit.column(line, 8), column, "{unit:?}");
            assert_eq!(Encoding::parse(unit.name()), unit);
        }
        assert_eq!(Encoding::Utf16.byte(line, 1), None);
        assert_eq!(Encoding::Utf16.byte("ab", 2), Some(2));
        assert_eq!(Encoding::Utf16.byte("ab", 3), None);
    }

    #[test]
    fn uris_round_trip() {
        let raw = if cfg!(windows) {
            r"C:\a b\🦀.rs"
        } else {
            "/a b/🦀.rs"
        };
        let text = uri(Path::new(raw));
        assert!(text.ends_with("/a%20b/%F0%9F%A6%80.rs"), "{text}");
        assert_eq!(path(&text), Some(raw.into()));
        assert_eq!(path("untitled:x"), None);
        assert_eq!(path("file:///%zz"), None);
    }

    #[test]
    fn frames() {
        let mut input = &b"X: y\r\ncontent-length: 2\r\n\r\n{}Content-Length: 1\r\n\r\n1"[..];
        assert_eq!(read_frame(&mut input).unwrap(), Some(json!({})));
        assert_eq!(read_frame(&mut input).unwrap(), Some(json!(1)));
        assert_eq!(read_frame(&mut input).unwrap(), None);
        assert!(read_frame(&mut &b"\r\n{}"[..]).is_err());
        let sent = frame(&json!("é"));
        assert_eq!(read_frame(&mut &sent[..]).unwrap(), Some(json!("é")));
    }

    #[test]
    fn normalized_paths() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), Path::new("/a/c"));
        assert_eq!(
            relative(Path::new("/a"), Path::new("/a/b/c")),
            Some("b/c".into())
        );
        assert_eq!(relative(Path::new("/a"), Path::new("/b")), None);
    }
}
