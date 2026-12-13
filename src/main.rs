mod broker;
mod edits;
mod lsp;
mod mux;
mod symbols;
mod tools;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_CLIENTS: usize = 64;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut root: Option<PathBuf> = None;
    let mut serve = false;
    let mut lsp_mode = false;
    let mut command = vec![];
    while let Some(arg) = args.next() {
        if arg == "--root" {
            root = Some(args.next().context("--root needs a directory")?.into());
        } else if arg == "lsp" {
            lsp_mode = true;
        } else if lsp_mode && arg == "--" {
            command.extend(args);
            break;
        } else if arg == "--broker" {
            serve = true;
        } else if arg == "--help" || arg == "-h" {
            println!(
                "structured-tools [--root DIRECTORY]\nRun the MCP server over stdio. Defaults to the nearest Git root or current directory.\n\nstructured-tools lsp [--root DIRECTORY] -- SERVER [ARGS...]\nShare a language server over standard LSP stdio."
            );
            return Ok(());
        } else {
            anyhow::bail!("unknown argument {arg:?}");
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
    .context("resolving project root")?;
    ensure!(root.is_dir(), "project root must be a directory");
    if serve {
        return broker::serve(root, command);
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
                Err(err) => (true, format!("{err:#}")),
            };
            json!({"content":[{"type":"text","text":text}],"isError":failed})
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
