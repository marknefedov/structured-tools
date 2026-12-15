//! Summarize an explicitly requested check without changing its outcome.
use crate::Result;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::process::{Command, ExitCode};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const USAGE: &str = "usage: structured-tools verify -- COMMAND [ARG...]";
const WIDTH: usize = 240;
const TAIL: usize = 4;
const FOCUS: usize = 6;
const DRAIN_GRACE: Duration = Duration::from_millis(250);

type Line = (usize, String);

#[derive(Default)]
struct Summary {
    lines: usize,
    hints: [Option<Line>; 3],
    focus: BTreeMap<usize, String>,
    context: usize,
    tail: VecDeque<Line>,
    incomplete: bool,
}

// Keep the unterminated line alongside the summary so a timed-out drain
// still reports the final bytes already received from the direct child.
#[derive(Default)]
struct Capture {
    summary: Summary,
    line: Vec<u8>,
}

impl Capture {
    fn read(mut input: impl Read, shared: &Mutex<Self>) -> io::Result<()> {
        let mut buf = [0; 8192];
        loop {
            let n = match input.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            // Never hold the lock across a blocking pipe read.
            let mut capture = shared.lock().unwrap();
            let Self { summary, line } = &mut *capture;
            for &b in &buf[..n] {
                if matches!(b, b'\n' | b'\r') {
                    summary.push(line);
                    line.clear();
                } else if line.len() <= WIDTH {
                    line.push(b);
                }
            }
        }
    }

    fn finish(mut self) -> Summary {
        self.summary.push(&self.line);
        self.summary
    }
}

// Descendants can outlive a checker and inherit both output handles. Drain
// concurrently to prevent backpressure, then allow only a short wait for EOF.
// The CLI can exit with its reader still blocked on an inherited handle.
fn run(
    reader: io::PipeReader,
    wait: impl FnOnce() -> io::Result<Option<i32>>,
    out: impl Write,
) -> io::Result<ExitCode> {
    let capture = Arc::new(Mutex::new(Capture::default()));
    let shared = Arc::clone(&capture);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(Capture::read(reader, &shared));
    })?;
    let code = wait()?;
    let incomplete = match rx.recv_timeout(DRAIN_GRACE) {
        Ok(result) => {
            result?;
            false
        }
        Err(mpsc::RecvTimeoutError::Timeout) => true,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(io::Error::other("output reader stopped"));
        }
    };
    let mut summary = std::mem::take(&mut *capture.lock().unwrap()).finish();
    summary.incomplete = incomplete;
    summary.report(code, out)
}

impl Summary {
    fn push(&mut self, bytes: &[u8]) {
        let raw = String::from_utf8_lossy(&bytes[..bytes.len().min(WIDTH)]);
        let mut line = raw.trim().replace(char::is_control, " ");
        if bytes.len() > WIDTH {
            line.push('…');
        }
        if line.is_empty() {
            return;
        }
        self.lines += 1;
        let lower = line.to_ascii_lowercase();
        let has = |markers: &[&str]| markers.iter().any(|s| lower.contains(s));
        // These are excerpts, never evidence that a command passed or failed.
        for (slot, matched) in self.hints.iter_mut().zip([
            has(&[
                "no test",
                "ran 0 tests",
                "running 0 tests",
                "collected 0 items",
            ]),
            has(&["skipped", "--- skip:", "skip ("]),
            lower.contains("warning"),
        ]) {
            if matched && slot.is_none() {
                *slot = Some((self.lines, line.clone()));
            }
        }
        // A passing Rust test can have "error" or "panic" in its name.
        // Pytest puts the useful diff on later E-prefixed lines.
        if self.focus.len() < FOCUS && !lower.ends_with(" ... ok") && line != "E" {
            if has(&[
                "error",
                "fail:",
                "failed ",
                "panic",
                "fatal",
                "exception",
                "assert",
                "traceback",
            ]) {
                self.context = 3;
            }
            if self.context != 0 || line.starts_with("E  ") {
                self.focus.insert(self.lines, line.clone());
                self.context = self.context.saturating_sub(1);
            }
        }
        if self.tail.len() == TAIL {
            self.tail.pop_front();
        }
        self.tail.push_back((self.lines, line));
    }

    fn report(self, code: Option<i32>, mut out: impl Write) -> io::Result<ExitCode> {
        let mut excerpts = BTreeMap::new();
        if code == Some(0) {
            excerpts.extend(self.hints.into_iter().flatten());
        } else {
            excerpts = self.focus;
            excerpts.extend(self.tail);
        }
        match code {
            Some(n) => write!(out, "exit {n}")?,
            None => write!(out, "terminated without exit code")?,
        }
        if self.incomplete {
            write!(out, " (output incomplete)")?;
        }
        let omitted = self.lines - excerpts.len();
        if omitted != 0 {
            let unit = if omitted == 1 { "line" } else { "lines" };
            write!(out, " ({omitted} {unit} omitted)")?;
        }
        writeln!(out)?;
        for line in excerpts.into_values() {
            writeln!(out, "{line}")?;
        }
        Ok(code
            .and_then(|n| u8::try_from(n).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from))
    }
}

pub fn cli(args: &[OsString]) -> Result<ExitCode> {
    if matches!(args, [flag] if flag == "-h" || flag == "--help") {
        println!(
            "{USAGE}\nRun a trusted command directly. Show exit status, sample warnings or skipped tests on success, and show likely errors and the tail on failure. Output is clipped. Run directly for full logs."
        );
        return Ok(ExitCode::SUCCESS);
    }
    let [separator, program, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    ensure!(separator == "--" && !program.is_empty(), "{USAGE}");
    let (reader, writer) = io::pipe()?;
    let wait = || {
        let status = Command::new(program)
            .args(rest)
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .status()?;
        Ok(status.code())
    };
    Ok(run(reader, wait, io::stdout().lock())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(input: &[u8], code: Option<i32>) -> (ExitCode, String) {
        let mut out = vec![];
        let shared = Mutex::new(Capture::default());
        Capture::read(input, &shared).unwrap();
        let status = shared
            .into_inner()
            .unwrap()
            .finish()
            .report(code, &mut out)
            .unwrap();
        (status, String::from_utf8(out).unwrap())
    }

    #[test]
    fn success_retains_hints_without_repeating_lines() {
        let out = report(
            b"ok\r\nwarning: first\nwarning: second\n[no test files]\n3 skipped, 1 warning",
            Some(0),
        );
        assert_eq!(out.0, ExitCode::SUCCESS);
        assert_eq!(report(b"PASS", Some(0)).1, "exit 0 (1 line omitted)\n");
        assert_eq!(
            out.1,
            "exit 0 (2 lines omitted)\nwarning: first\n[no test files]\n3 skipped, 1 warning\n"
        );
    }

    #[test]
    fn inherited_writer_retains_partial_output_and_child_status() {
        let (reader, mut writer) = io::pipe().unwrap();
        let mut out = vec![];
        let wait = || {
            writer.write_all(b"error: failed\npartial")?;
            Ok(Some(7))
        };
        let status = run(reader, wait, &mut out).unwrap();
        // Simulate an inherited descriptor held past the child's exit.
        drop(writer);
        assert_eq!(status, ExitCode::from(7));
        assert_eq!(out, b"exit 7 (output incomplete)\nerror: failed\npartial\n");
    }

    #[test]
    fn drains_full_pipe_before_checker_exits() {
        let (reader, mut writer) = io::pipe().unwrap();
        let mut out = vec![];
        let wait = || {
            writer.write_all(&vec![b'x'; 1_000_000])?;
            writer.write_all(b"\nwarning: complete")?;
            drop(writer);
            Ok(Some(0))
        };
        let status = run(reader, wait, &mut out).unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
        assert_eq!(out, b"exit 0 (1 line omitted)\nwarning: complete\n");
    }

    #[test]
    fn errors_and_tail_survive_floods_and_overlaps() {
        let log = format!(
            "{}--- FAIL: First\nwhy\n{}failed last\nend",
            "ok\n".repeat(1000),
            "noise\n".repeat(1000)
        );
        let (code, text) = report(log.as_bytes(), Some(42));
        assert_eq!(code, ExitCode::from(42));
        assert!(text.contains("--- FAIL: First\nwhy\n"));
        assert!(text.ends_with("failed last\nend\n"));
        assert!(text.lines().count() <= 1 + FOCUS + TAIL);
        assert_eq!(report(b"error: bad", Some(1)).1, "exit 1\nerror: bad\n");
    }

    #[test]
    fn keeps_assertion_diffs_after_passing_tests_and_before_a_long_tail() {
        let log = format!(
            "{}>   assert got == expected\nE   AssertionError\nE   \nE   Omitting identical items\nE   Left contains 1 more item:\nE   {{'unexpected': True}}\n{}",
            "test handles_error ... ok\n".repeat(50),
            "other output\n".repeat(50),
        );
        let (_, text) = report(log.as_bytes(), Some(1));
        assert!(text.contains("'unexpected': True"));
        assert!(!text.contains("handles_error"));
    }

    #[test]
    fn bounds_long_binary_lines_and_never_wraps_failure_to_success() {
        let mut log = vec![b'x'; 200_000];
        log.extend_from_slice(b"\r\xff\0end");
        let (code, text) = report(&log, None);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(text.ends_with("…\n� end\n"));
        assert!(text.len() < WIDTH + 100);
        assert_eq!(report(b"", Some(256)).0, ExitCode::FAILURE);
    }
}
