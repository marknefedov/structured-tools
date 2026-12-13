//! Language server process and wire primitives shared by the router.
use crate::tools::{file_uri, simplified};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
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
    Err(format!("cannot find {key} on PATH. Install it or set {var} to its absolute path").into())
}

pub struct Child {
    pub inner: tokio::process::Child,
    #[cfg(windows)]
    job: Option<win_job::Job>,
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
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
        if let Some(pid) = self.inner.id() {
            unsafe { kill(-(pid as i32), 9) };
        }
        let _ = self.inner.start_kill();
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

pub fn spawn(
    root: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> Result<Child> {
    let mut std_cmd = std::process::Command::new(program);
    std_cmd
        .args(args)
        .current_dir(simplified(root))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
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
            unsafe extern "C" {
                fn prctl(option: i32, ...) -> i32;
            }
            std_cmd.pre_exec(|| {
                unsafe { prctl(1, 9usize, 0usize, 0usize, 0usize) }; // PR_SET_PDEATHSIG, SIGKILL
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
    Ok(Child {
        inner,
        #[cfg(windows)]
        job,
    })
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
        if let Some((name, n)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(n.trim().parse::<usize>()?);
        }
    }
    let n = length.ok_or("missing Content-Length")?;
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

    #[cfg(windows)]
    #[tokio::test]
    async fn attaches_windows_job_object() {
        let mut child = spawn(&env::temp_dir(), Path::new("cmd.exe"), ["/c", "exit", "0"]).unwrap();
        assert!(child.job.is_some());
        let _ = child.inner.wait().await;
    }
}
