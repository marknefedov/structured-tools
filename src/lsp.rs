//! Language server process and wire primitives shared by the router.
use crate::tools::file_uri;
use anyhow::{Context, Result, bail, ensure};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{env, io};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};
use tokio::process::Command;

pub fn initialize(root: &Path) -> Result<Value> {
    let folder = json!({"uri":file_uri(root)?,"name":root.file_name().unwrap_or_default().to_string_lossy()});
    Ok(json!({
        "processId":std::process::id(),"rootUri":folder["uri"],
        "workspaceFolders":[folder],
        "capabilities":{
                "experimental":{"serverStatusNotification":true},
                "workspace":{"workspaceFolders":true,"configuration":true},
                "textDocument":{
                    "documentSymbol":{"hierarchicalDocumentSymbolSupport":true},
                    "diagnostic":{}, "publishDiagnostics":{"versionSupport":true},
                    "callHierarchy":{}, "typeHierarchy":{}, "typeDefinition":{},
                    "codeAction":{"codeActionLiteralSupport":{"codeActionKind":{"valueSet":["","quickfix","refactor","source"]}}}
                },
                "general":{"positionEncodings":["utf-16"]}
            }

    }))
}

pub fn executable(key: &str) -> Result<PathBuf> {
    let var = format!(
        "STRUCTURED_TOOLS_{}",
        key.replace('-', "_").to_ascii_uppercase()
    );
    if let Some(path) = env::var_os(&var) {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "{var} must be an absolute executable path"
        );
        return Ok(path);
    }
    // Resolve before setting the child's working directory. Don't implicitly
    // pick up binaries from a repository on Windows.
    let path = env::var_os("PATH").unwrap_or_default();
    for dir in env::split_paths(&path).filter(|dir| dir.is_absolute()) {
        for suffix in if cfg!(windows) {
            &[".exe", ".cmd", ".bat"][..]
        } else {
            &[""][..]
        } {
            let file = dir.join(format!("{key}{suffix}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if !file
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                {
                    continue;
                }
            }
            if file.is_file() {
                return Ok(file);
            }
        }
    }
    bail!("cannot find {key} on PATH. Install it or set {var} to its absolute path")
}

pub fn spawn(
    root: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> Result<Box<dyn ChildWrapper>> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dunce::simplified(root))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cmd = CommandWrap::from(cmd);
    cmd.wrap(KillOnDrop);
    #[cfg(windows)]
    cmd.wrap(process_wrap::tokio::CreationFlags(0x08000000))
        .wrap(process_wrap::tokio::JobObject);
    #[cfg(unix)]
    cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(target_os = "linux")]
    cmd.wrap(process_wrap::tokio::PropagateThreadDeath::default());
    let child = cmd
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;

    Ok(child)
}

pub async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let mut length = None;
    let mut headers = reader.take(8192);
    loop {
        let mut line = String::new();
        if headers.read_line(&mut line).await? == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof))
                .context("language server closed stdout or sent oversized headers");
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, n)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(n.trim().parse::<usize>()?);
        }
    }
    let n = length.context("missing Content-Length")?;
    ensure!(n <= 16 * 1024 * 1024, "LSP frame exceeds 16 MiB");
    let mut body = vec![0; n];
    reader.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_use_byte_lengths_and_leave_the_next_message_intact() {
        let mut input = "Content-Type: application/json\r\ncontent-length: 6\r\n\r\n\"🦀\"Content-Length: 2\n\n{}".as_bytes();
        assert_eq!(read_frame(&mut input).await.unwrap(), "🦀");
        assert_eq!(read_frame(&mut input).await.unwrap(), json!({}));
        assert!(input.is_empty());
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
}
