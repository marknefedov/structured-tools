// Windows needs one call that the standard library does not offer, in daemon.rs.
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg_attr(windows, deny(unsafe_code))]
//! Exact code references, renames and checks for coding agents and shells.
macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err($crate::Error::from(format!($($arg)+)));
        }
    };
}
mod check;
mod daemon;
mod find;
mod index;
mod lsp;
mod memory;
mod query;
mod registry;
mod rename;
mod scan;
mod server;
mod show;
mod target;

use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use target::{Base, Scope};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = "st: read, trace and rename code by symbol instead of by text.
For Go, Rust, TypeScript, JavaScript, Python and any language whose server is installed.

  st find retry upload after timeout
                             the functions and types that match these keywords best,
                             by file, then the first one in full
      -l (path:line only)  --within DIR
  st show Heap.Delete        its source, what it uses, who uses it, and its tests
      several names at once, a file for its outline, path:line for what is there
      -s (source only)  -n (line numbers)  --within DIR
  st refs Heap.Delete        every use, as the language server resolves it
      -l (path:line only)  --calls  --no-tests  --within DIR
      --scope (add the enclosing function)
  st rename Heap.Delete=Remove Queue.pop=take        edits all files, or none
      --no-comments (leave comments alone)  --dry-run
  st callers Heap.Delete     functions that use it, --depth 3 for their callers
  st def 'Heap.*'            where names are declared
  st check                   type errors in your edit and in the code that uses it

A target is a name, Type.member, path:line[:col], or - for a list on standard
input, such as the output of st def or rg --vimgrep. Results are path:line:col:text.

find, show and def read the files and answer in seconds. The others ask the
language server, which can take a minute or more to load in a large repository
the first time.
refs and rename also explain every other match of the same word. Either nothing
is left to check, so a text search would add nothing, or each open line is
listed after a ? with the reason. With --strict they exit with status 3 if
any line is open.
Other commands: st status, st stop. Put --root DIR before a command to use\nthat directory instead of the enclosing Git repository.";

/// Exit status of --strict when places are left to check by hand.
const OPEN: u8 = 3;

/// Places that a command left to check by hand.
pub static LEFT: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub struct Error(String);
pub type Result<T> = std::result::Result<T, Error>;
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl From<String> for Error {
    fn from(text: String) -> Self {
        Self(text)
    }
}
impl From<&str> for Error {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self(e.to_string())
    }
}

/// Words and flags shared by the commands.
#[derive(Default)]
pub struct Options {
    pub words: Vec<String>,
    pub within: Option<String>,
    pub no_tests: bool,
    pub calls: bool,
    pub scope: bool,
    pub dry_run: bool,
    pub lines: bool,
    pub source: bool,
    pub numbers: bool,
    pub no_comments: bool,
    pub warnings: bool,
    pub strict: bool,
    pub depth: usize,
}

impl Options {
    /// None after printing help.
    pub fn parse(
        args: &[String],
        usage: &str,
        text: &str,
        allowed: &[&str],
    ) -> Result<Option<Self>> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            println!("usage: {usage}\n{text}");
            return Ok(None);
        }
        let out = Self::read(args, usage, allowed)?;
        ensure!(!out.words.is_empty(), "usage: {usage}");
        Ok(Some(out))
    }

    pub fn read(args: &[String], usage: &str, allowed: &[&str]) -> Result<Self> {
        let mut out = Self {
            depth: 1,
            ..Self::default()
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') || arg == "-" {
                out.words.push(arg.clone());
                continue;
            }
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            // Renames always write. Other tools need a flag for that.
            if matches!(flag, "--write" | "-w" | "--apply") && allowed.contains(&"--dry-run") {
                continue;
            }
            // Accept the names other tools use for the same thing.
            let flag = match flag {
                "-n" if allowed.contains(&"--numbers") => "--numbers",
                "-n" | "--preview" => "--dry-run",
                "-l" => "--lines",
                "-s" => "--source",
                "-d" => "--depth",
                "--exclude-tests" => "--no-tests",
                "--in" => "--within",
                other => other,
            };
            ensure!(
                allowed.contains(&flag),
                "unknown option {arg}\nusage: {usage}"
            );
            let mut value = || {
                let next = inline.clone().or_else(|| args.next().cloned());
                next.ok_or_else(|| Error::from(format!("{flag} needs a value")))
            };
            match flag {
                "--within" => out.within = Some(value()?),
                "--depth" => {
                    let depth = value()?.parse::<usize>();
                    out.depth = depth.map_err(|_| "--depth needs a number")?.clamp(1, 10);
                }
                "--no-tests" => out.no_tests = true,
                "--calls" => out.calls = true,
                "--scope" => out.scope = true,
                "--dry-run" => out.dry_run = true,
                "--lines" => out.lines = true,
                "--source" => out.source = true,
                "--numbers" => out.numbers = true,
                "--strict" => out.strict = true,
                "--no-comments" => out.no_comments = true,
                _ => out.warnings = true,
            }
        }
        Ok(out)
    }

    pub fn scope(&self, base: &Base) -> Result<Scope> {
        Ok(Scope {
            within: self.within.as_ref().map(|d| base.dir(d)).transpose()?,
            no_tests: self.no_tests,
        })
    }
}

fn control(op: &str) -> Result<()> {
    let base = Base::find()?;
    let mut client = daemon::Client::new(&base.root);
    match client.control(op)? {
        None => println!("no background process for {}", base.root.display()),
        Some(_) if op == "stop" => println!("stopped"),
        Some(rows) if lsp::items(&rows).is_empty() => println!("running, no language server yet"),
        Some(rows) => {
            for row in lsp::items(&rows) {
                let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
                let state = match (row["ready"] == true, text("progress")) {
                    (true, _) => "ready".to_owned(),
                    (false, what) if what.is_empty() => "starting".to_owned(),
                    (false, what) => what,
                };
                println!(
                    "{}\tpid {}\t{}\t{state}",
                    text("server"),
                    row["pid"],
                    text("root")
                );
            }
        }
    }
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    if let [flag, dir, rest @ ..] = args
        && flag == "--root"
    {
        // The first one counts.
        let _ = target::ROOT.set(dir.clone());
        return run(rest);
    }
    let (command, rest) = match args {
        [] => ("--help", args),
        [command, rest @ ..] => (command.as_str(), rest),
    };
    match command {
        "def" => query::def(rest),
        "find" => find::cli(rest),
        "show" | "read" => show::cli(rest),
        "refs" => query::refs(rest),
        "callers" => query::callers(rest),
        "rename" => rename::cli(rest),
        "check" => check::cli(rest),
        "status" | "stop" => control(command),
        "--daemon" => daemon::serve(rest.first().ok_or("missing root")?.as_ref()),
        "--version" | "-V" => {
            println!("st {VERSION}");
            Ok(())
        }
        "--help" | "-h" | "help" => {
            println!("{HELP}");
            Ok(())
        }
        other => Err(format!("unknown command {other}\n\n{HELP}").into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match run(&args) {
        Ok(()) if LEFT.load(Ordering::Relaxed) > 0 => ExitCode::from(OPEN),
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("st: {e}");
            ExitCode::FAILURE
        }
    }
}
