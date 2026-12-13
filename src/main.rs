macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err($crate::Error::from(format!($($arg)+)));
        }
    };
}

mod broker;
mod edits;
mod lsp;
mod mux;
mod symbols;
mod tools;

use serde_json::{Value, json};
use std::borrow::Cow;
use std::env;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Message(Cow<'static, str>),
    #[error("{0}: {1}")]
    Context(Cow<'static, str>, #[source] Box<Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Int(#[from] std::num::ParseIntError),
    #[error("timed out")]
    Timeout(#[from] tokio::time::error::Elapsed),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn context(self, context: impl Into<Cow<'static, str>>) -> Self {
        Self::Context(context.into(), Box::new(self))
    }
}

impl From<&'static str> for Error {
    fn from(s: &'static str) -> Self {
        Self::Message(Cow::Borrowed(s))
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Self::Message(Cow::Owned(s))
    }
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut root: Option<PathBuf> = None;
    let mut serve = false;
    let mut lsp_mode = false;
    let mut command = vec![];
    while let Some(arg) = args.next() {
        if arg == "--root" {
            root = Some(args.next().ok_or("--root needs a directory")?.into());
        } else if arg == "lsp" {
            lsp_mode = true;
        } else if lsp_mode && arg == "--" {
            command.extend(args);
            break;
        } else if arg == "--broker" {
            serve = true;
        } else if arg == "--version" || arg == "-V" {
            println!("structured-tools {VERSION}");
            return Ok(());
        } else if arg == "--help" || arg == "-h" {
            println!(
                "structured-tools [--root DIRECTORY]\nRun the MCP server over stdio. Defaults to the nearest Git root or current directory.\n\nstructured-tools lsp [--root DIRECTORY] -- SERVER [ARGS...]\nShare a language server over standard LSP stdio.\n\nstructured-tools --version, -V\nPrint the version and exit."
            );
            return Ok(());
        } else {
            return Err(format!("unknown argument {arg:?}").into());
        }
    }
    if lsp_mode {
        ensure!(!command.is_empty(), "expected lsp -- SERVER [ARGS...]");
        if !serve {
            return mux::proxy(root, command);
        }
    }
    let root = match root {
        Some(path) => path,
        None => {
            let cwd = env::current_dir()?;
            cwd.ancestors()
                .find(|p| p.join(".git").exists())
                .unwrap_or(&cwd)
                .to_owned()
        }
    }
    .canonicalize()
    .map_err(|e| Error::from(e).context("resolving project root"))?;
    ensure!(root.is_dir(), "project root must be a directory");
    if serve {
        return broker::serve(root);
    }

    let mut client = broker::Client::open(root)?;
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = match serde_json::from_str(&line?) {
            Ok(msg) => handle(&mut client, msg),
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
        };
        if let Some(reply) = reply {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn handle(client: &mut broker::Client, msg: Value) -> Option<Value> {
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Some(error(Value::Null, -32600, "Invalid request"));
    }
    let id = msg.get("id")?.clone(); // Notifications have no reply.
    let params = &msg["params"];
    let result = match msg["method"].as_str()? {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or("2025-11-25");
            json!({"protocolVersion":version,"capabilities":{"tools":{}},
                "serverInfo":{"name":"structured-tools","version":VERSION}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools::list()}),
        "tools/call" => {
            if !tools::known(params["name"].as_str().unwrap_or_default()) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            let (failed, text) = match client.call(params) {
                Ok(data) => (false, data.to_string()),
                Err(err) => (true, err.to_string()),
            };
            json!({"content":[{"type":"text","text":text}],"isError":failed})
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
