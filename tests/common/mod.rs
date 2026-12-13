#![allow(dead_code)]
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let dir = env::temp_dir().join(format!(
            "structured-tools-{tag}-{:x}-{:x}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap_or(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while fs::remove_dir_all(&self.0).is_err() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn scrub_command(cmd: &mut Command, state_root: &Path, home: &Path) {
    let xdg = state_root.join("env-cfg");
    let _ = fs::create_dir_all(&xdg);
    for (k, _) in env::vars_os() {
        if k.to_str()
            .is_some_and(|s| s.starts_with("STRUCTURED_TOOLS_"))
        {
            cmd.env_remove(k);
        }
    }
    cmd.env("PATH", "")
        .env("STRUCTURED_TOOLS_NO_TOOL_DIRS", "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TMP", state_root)
        .env("TEMP", state_root)
        .env("TMPDIR", state_root)
        .env("APPDATA", &xdg)
        .env("LOCALAPPDATA", &xdg)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("XDG_DATA_HOME", &xdg)
        .env_remove("MISE_SHIMS_DIR")
        .env_remove("MISE_DATA_DIR")
        .env_remove("CARGO_HOME")
        .env_remove("GOPATH")
        .env_remove("GOBIN");
}

pub fn file_uri(path: &Path) -> String {
    let raw = path.to_str().unwrap();
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let mut uri = String::from("file://");
    #[cfg(windows)]
    {
        let b = raw.as_bytes();
        uri.push('/');
        uri.push((b[0] as char).to_ascii_lowercase());
        uri.push(':');
        encode_uri_bytes(&mut uri, raw[2..].replace('\\', "/").as_bytes());
    }
    #[cfg(not(windows))]
    {
        encode_uri_bytes(&mut uri, raw.as_bytes());
    }
    uri
}

fn encode_uri_bytes(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

pub fn write_lsp_frame(out: &mut impl Write, mut msg: Value) {
    msg["jsonrpc"] = json!("2.0");
    let text = msg.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{text}", text.len()).unwrap();
    out.flush().unwrap();
}

pub fn read_lsp_frame(input: &mut impl BufRead) -> Option<Value> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap() == 0 {
            return None;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("Content-Length")
        {
            len = Some(v.trim().parse().unwrap());
        }
    }
    let n = len?;
    let mut data = vec![0; n];
    input.read_exact(&mut data).unwrap();
    Some(serde_json::from_slice(&data).unwrap())
}
