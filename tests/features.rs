//! End-to-end tests for MCP tools, global multi-project routing, multi-LSP
//! merging, trust enforcement, and editor LSP proxying.
mod common;

use common::{TempDir, file_uri, read_lsp_frame, scrub_command, write_lsp_frame};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

fn range(start: u32, end: u32) -> Value {
    json!({"start":{"line":0,"character":start},"end":{"line":0,"character":end}})
}

struct FakeArgs {
    tag: Option<String>,
    encoding: Option<String>,
    fail_diag: bool,
    silent_diag: bool,
    multi_doc: bool,
}

impl FakeArgs {
    fn parse() -> Self {
        let mut args = env::args().skip(1);
        let mut parsed = Self {
            tag: None,
            encoding: None,
            fail_diag: false,
            silent_diag: false,
            multi_doc: false,
        };
        while let Some(a) = args.next() {
            match a.as_str() {
                "--tag" => parsed.tag = args.next(),
                "--encoding" => parsed.encoding = args.next(),
                "--fail-diag" => parsed.fail_diag = true,
                "--silent-diag" => parsed.silent_diag = true,
                "--multi-doc" => parsed.multi_doc = true,
                _ => (),
            }
        }
        parsed
    }
}

fn fake() {
    let opts = FakeArgs::parse();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut doc = Value::Null;
    let mut docs: HashMap<String, Value> = HashMap::new();
    let mut folders = Value::Null;
    let mut init_root = Value::Null;
    let mut init_opts = Value::Null;
    let mut waiting = Value::Null;
    let diag_msg = opts.tag.as_deref().unwrap_or("test");
    let diagnostics = json!([{"message": diag_msg, "range": range(3, 4)}]);

    while let Some(msg) = read_lsp_frame(&mut input) {
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        let params = &msg["params"];
        let result = match method {
            "initialize" => {
                folders = params["workspaceFolders"].clone();
                init_root = params["rootUri"].clone();
                init_opts = params["initializationOptions"].clone();
                if let Some(tok) = params.get("workDoneToken").filter(|v| !v.is_null()) {
                    write_lsp_frame(
                        &mut output,
                        json!({"method":"$/progress","params":{"token":tok,"value":{"kind":"begin","title":"starting"}}}),
                    );
                }
                let mut caps = json!({
                    "textDocumentSync": 2,
                    "diagnosticProvider": !opts.silent_diag && (opts.tag.is_some() || Path::new("pull").exists()),
                    "workspace": {"workspaceFolders": {"supported": true, "changeNotifications": true}}
                });
                if let Some(enc) = &opts.encoding {
                    caps["positionEncoding"] = json!(enc);
                }
                let mut res = json!({"capabilities": caps, "pid": std::process::id()});
                if let Some(t) = &opts.tag {
                    res["serverInfo"] = json!({"name": t});
                }
                res
            }
            "textDocument/didOpen" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                assert!(!uri.is_empty());
                if opts.tag.is_none() && !opts.multi_doc && !Path::new("multi-doc").exists() {
                    assert!(doc.is_null());
                }
                doc = params["textDocument"].clone();
                docs.insert(uri.to_owned(), doc.clone());
                if opts.tag.is_none()
                    && !opts.silent_diag
                    && env::var_os("SCRIPT_MCP").is_some()
                    && !Path::new("pull").exists()
                    && !Path::new("mixed").exists()
                {
                    write_lsp_frame(
                        &mut output,
                        json!({"method":"textDocument/publishDiagnostics","params":{"uri":doc["uri"],"version":doc["version"],"diagnostics":diagnostics}}),
                    );
                }
                continue;
            }
            "textDocument/didClose" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                assert!(!uri.is_empty());
                docs.remove(uri);
                if doc["uri"].as_str() == Some(uri) {
                    doc = Value::Null;
                }
                continue;
            }
            "textDocument/didChange" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                let multi = opts.multi_doc || Path::new("multi-doc").exists();
                let target = if multi {
                    docs.get_mut(uri).unwrap_or(&mut doc)
                } else {
                    &mut doc
                };
                let change = &params["contentChanges"][0];
                if change.get("range").is_none() {
                    target["text"] = change["text"].clone();
                } else if change["range"]["start"]["line"] == 99 {
                    target["text"] = json!("fn desynced() {}");
                } else {
                    assert_eq!(target["text"], "fn f() {}");
                    assert_eq!(change["range"], range(3, 4));
                    target["text"] =
                        json!(format!("fn {}() {{}}", change["text"].as_str().unwrap()));
                }
                target["version"] = params["textDocument"]["version"].clone();
                if multi {
                    doc = target.clone();
                }
                continue;
            }
            "workspace/didChangeWatchedFiles" => {
                if Path::new("record_watched").exists() {
                    // The reader treats the final filename as a ready signal.
                    fs::write(
                        "watched.tmp",
                        serde_json::to_string(&params["changes"]).unwrap(),
                    )
                    .unwrap();
                    fs::rename("watched.tmp", "watched.json").unwrap();
                }
                continue;
            }
            "test/stderr" => {
                let mut err = io::stderr().lock();
                writeln!(err, "{}", params["text"].as_str().unwrap_or_default()).unwrap();
                err.flush().unwrap();
                continue;
            }
            "workspace/didChangeWorkspaceFolders" => {
                folders = params["event"]["added"].clone();
                continue;
            }
            "test/status" => {
                json!({"pid":std::process::id(),"folders":folders,"doc":doc,"open_count":docs.len()})
            }
            "test/diagnostics" => {
                write_lsp_frame(
                    &mut output,
                    json!({"method":"textDocument/publishDiagnostics","params":{"uri":doc["uri"],"version":doc["version"],"diagnostics":diagnostics}}),
                );
                continue;
            }
            "test/pair" => {
                if waiting.is_null() {
                    waiting = id.clone();
                    continue;
                }
                assert_ne!(id, &waiting);
                write_lsp_frame(&mut output, json!({"id":id,"result":params}));
                write_lsp_frame(&mut output, json!({"id":waiting.take(),"result":"first"}));
                continue;
            }
            "textDocument/hover" => {
                if let Some(t) = &opts.tag {
                    json!({
                        "contents": t,
                        "root": init_root,
                        "init_opts": init_opts,
                        "pid": std::process::id(),
                        "doc_text": doc["text"],
                        "language_id": doc["languageId"]
                    })
                } else {
                    waiting = id.clone();
                    if Path::new("record_hover").exists() {
                        fs::write("hover-started", "").unwrap();
                    }
                    write_lsp_frame(&mut output, json!({"method":"test/lookupStarted"}));
                    continue;
                }
            }
            "test/finish" => {
                write_lsp_frame(
                    &mut output,
                    json!({"id":waiting.take(),"result":"outdated"}),
                );
                continue;
            }
            "test/wait" => {
                waiting = id.clone();
                continue;
            }
            "$/cancelRequest" => {
                assert_eq!(params["id"], waiting);
                write_lsp_frame(
                    &mut output,
                    json!({"id":waiting.take(),"error":{"code":-32800,"message":"cancelled"}}),
                );
                continue;
            }
            "test/ask" => {
                waiting = id.clone();
                write_lsp_frame(
                    &mut output,
                    json!({"id":"reverse","method":params["method"],"params":params["params"]}),
                );
                continue;
            }
            "workspace/executeCommand" => {
                waiting = id.clone();
                write_lsp_frame(
                    &mut output,
                    json!({"id":"reverse","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}),
                );
                continue;
            }
            "" => {
                assert_eq!(id, "reverse");
                write_lsp_frame(
                    &mut output,
                    json!({"id":waiting.take(),"result":msg["result"]}),
                );
                continue;
            }
            "textDocument/documentSymbol" => {
                json!([{"name":"Outer","kind":5,"range":range(0,9),"selectionRange":range(0,2),"children":[
                    {"name":"f","kind":6,"range":range(0,9),"selectionRange":range(3,4)}
                ]}])
            }
            "workspace/symbol" => {
                let tag = opts.tag.as_deref().unwrap_or("default");
                json!([{"name": format!("Sym_{tag}"), "kind": 12, "location": {"uri": doc["uri"], "range": range(0, 1)}}])
            }
            "textDocument/references" => {
                if Path::new("hold_refs").exists() {
                    waiting = id.clone();
                    write_lsp_frame(&mut output, json!({"method":"test/lookupStarted"}));
                    continue;
                }
                assert_eq!(params["position"]["character"], 3);
                let mut refs = vec![json!({"uri":doc["uri"],"range":range(3,4)})];
                if Path::new("used").exists() {
                    refs.push(json!({"uri":doc["uri"],"range":range(10,11)}));
                }
                json!(refs)
            }
            "textDocument/diagnostic" => {
                if opts.fail_diag {
                    write_lsp_frame(
                        &mut output,
                        json!({"id":id,"error":{"code":-32603,"message":"diag failed"}}),
                    );
                    continue;
                }
                let items = if opts.encoding.as_deref() == Some("utf-8") {
                    // For "🦀 fn": 🦀 is 4 UTF-8 bytes, space is byte 4, "fn" is bytes 5..7.
                    json!([{"message": diag_msg, "range": range(5, 7)}])
                } else {
                    diagnostics.clone()
                };
                json!({"kind": "full", "items": items})
            }
            "textDocument/rename" => {
                if let Ok(target_uri) = fs::read_to_string("rename_changes_target") {
                    let target_uri = target_uri.trim().to_owned();
                    json!({"changes": {target_uri: [{"range": range(3, 4), "newText": params["newName"]}]}})
                } else if let Ok(target_uri) = fs::read_to_string("rename_doc_target") {
                    let target_uri = target_uri.trim().to_owned();
                    json!({"documentChanges": [{"textDocument": {"uri": target_uri, "version": null}, "edits": [{"range": range(3, 4), "newText": params["newName"]}]}]})
                } else {
                    json!({"documentChanges":[{"textDocument":{"uri":doc["uri"],"version":doc["version"]},"edits":[{"range":range(3,4),"newText":params["newName"]}]}]})
                }
            }
            "textDocument/prepareCallHierarchy" | "textDocument/prepareTypeHierarchy" => {
                json!([{"name":"f","data":"opaque"}])
            }
            "typeHierarchy/supertypes"
            | "typeHierarchy/subtypes"
            | "callHierarchy/incomingCalls"
            | "callHierarchy/outgoingCalls" => {
                assert_eq!(params["item"]["data"], "opaque");
                json!([method])
            }
            "textDocument/codeAction" => {
                if opts.fail_diag {
                    write_lsp_frame(
                        &mut output,
                        json!({"id":id,"error":{"code":-32603,"message":"action failed"}}),
                    );
                    continue;
                }
                if let Ok(targets) = fs::read_to_string("codeaction_targets") {
                    let mut lines = targets.lines();
                    let other_uri = lines.next().unwrap().trim().to_owned();
                    let self_uri = lines.next().unwrap().trim().to_owned();
                    json!([
                        {"title": "cross-peer", "edit": {"changes": {other_uri: [{"range": range(0, 1), "newText": "x"}]}}},
                        {"title": "self-only", "edit": {"changes": {self_uri: [{"range": range(0, 1), "newText": "y"}]}}}
                    ])
                } else if opts.tag.is_some() {
                    let received = params["context"]["diagnostics"].as_array();
                    let diag_ranges: Vec<Value> = received
                        .into_iter()
                        .flatten()
                        .map(|d| d["range"].clone())
                        .collect();
                    json!([{"title": diag_msg, "range": params["range"], "diag_count": diag_ranges.len(), "diag_ranges": diag_ranges}])
                } else {
                    assert_eq!(params["range"], range(3, 3));
                    json!([])
                }
            }
            "textDocument/typeDefinition"
            | "textDocument/signatureHelp"
            | "textDocument/documentHighlight" => {
                assert_eq!(params["position"]["character"], 3);
                json!(method)
            }
            "initialized" => continue,
            "shutdown" => Value::Null,
            "exit" => return,
            _ => panic!("unexpected {msg}"),
        };
        write_lsp_frame(&mut output, json!({"id":id,"result":result}));
    }
}

struct Client(Child, Receiver<Value>);

impl Client {
    fn spawn_cmd(mut cmd: Command, mcp: bool) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let msg = if mcp {
                    let mut line = String::new();
                    if input.read_line(&mut line).unwrap() == 0 {
                        return;
                    }
                    serde_json::from_str(&line).unwrap()
                } else if let Some(msg) = read_lsp_frame(&mut input) {
                    msg
                } else {
                    return;
                };
                if tx.send(msg).is_err() {
                    return;
                }
            }
        });
        Self(child, rx)
    }

    fn mcp_pinned(root: &Path, user_config: Option<&Path>, with_default_rust: bool) -> Self {
        let state_root = root.parent().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        scrub_command(&mut cmd, state_root, &state_root.join("home"));
        cmd.env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
            .env("SCRIPT_SERVER", "1")
            .env("SCRIPT_MCP", "1")
            .arg("--root")
            .arg(root);
        if with_default_rust {
            cmd.env(
                "STRUCTURED_TOOLS_RUST_ANALYZER",
                env::current_exe().unwrap(),
            );
        }
        if let Some(cfg) = user_config {
            cmd.env("STRUCTURED_TOOLS_CONFIG", cfg);
        }
        Self::spawn_cmd(cmd, true)
    }

    fn mcp_global(state_root: &Path, cwd: &Path, user_config: Option<&Path>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        scrub_command(&mut cmd, state_root, &state_root.join("home"));
        cmd.current_dir(cwd)
            .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
            .env("SCRIPT_SERVER", "1")
            .env("SCRIPT_MCP", "1");
        if let Some(cfg) = user_config {
            cmd.env("STRUCTURED_TOOLS_CONFIG", cfg);
        }
        Self::spawn_cmd(cmd, true)
    }

    fn editor(root: &Path, extra_server_args: &[&str], proxy_root_override: Option<&Path>) -> Self {
        let state_root = root.parent().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        scrub_command(&mut cmd, state_root, &state_root.join("home"));
        cmd.current_dir(root)
            .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
            .env("SCRIPT_SERVER", "1");
        if extra_server_args.is_empty() {
            cmd.env(
                "STRUCTURED_TOOLS_RUST_ANALYZER",
                env::current_exe().unwrap(),
            );
        }
        cmd.arg("lsp");
        if let Some(r) = proxy_root_override {
            cmd.arg("--root").arg(r);
        }
        cmd.arg("--")
            .arg(env::current_exe().unwrap())
            .args(extra_server_args);
        Self::spawn_cmd(cmd, false)
    }

    fn recv(&self) -> Value {
        self.1
            .recv_timeout(Duration::from_secs(10))
            .expect("client stalled or exited")
    }

    fn send(&mut self, msg: Value) {
        write_lsp_frame(self.0.stdin.as_mut().unwrap(), msg);
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"id":"same","method":method,"params":params}));
        let msg = self.recv();
        assert_eq!(msg["id"], "same", "{msg}");
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn status(&mut self) -> Value {
        self.request("test/status", json!({}))
    }

    fn mcp_send_raw(&mut self, msg: Value) {
        let out = self.0.stdin.as_mut().unwrap();
        writeln!(out, "{msg}").unwrap();
        out.flush().unwrap();
    }

    fn mcp_init(&mut self, with_roots: bool) {
        let caps = if with_roots {
            json!({"roots": {"listChanged": true}})
        } else {
            json!({})
        };
        self.mcp_send_raw(json!({"jsonrpc":"2.0","id":100,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":caps}}));
        let reply = self.recv();
        assert_eq!(reply["id"], 100);
        self.mcp_send_raw(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    }

    fn begin(&mut self, name: &str, mut args: Value) {
        args["path"] = json!("lib.rs");
        self.mcp_send_raw(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}));
    }

    fn tool(&mut self, name: &str, args: Value, fail: bool) -> Value {
        self.begin(name, args);
        let result = self.recv()["result"].clone();
        assert_eq!(result["isError"], fail, "{name}: {result}");
        if fail {
            return result;
        }
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = self.0.kill();
        }
        self.0.stdin.take();
        let _ = self.0.wait();
    }
}

fn call_tool(m: &mut Client, name: &str, args: Value, fail: bool) -> Value {
    m.mcp_send_raw(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}));
    let reply = m.recv();
    assert_eq!(reply["result"]["isError"], fail, "{name} {reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    if fail {
        json!(text)
    } else {
        serde_json::from_str(text).unwrap()
    }
}

fn editors(root: &Path) {
    let uri = file_uri(&root.join("lib.rs"));
    let folders = json!([{"name":"first","uri":format!("{}/", file_uri(root))},{"name":"second","uri":format!("{}/", file_uri(root.parent().unwrap()))}]);
    let init = |version: u32| {
        let mut c = Client::editor(root, &[], None);
        let pid = c.request(
            "initialize",
            json!({"processId":version,"capabilities":{},"workspaceFolders":folders}),
        )["pid"]
            .clone();
        c.send(json!({"method":"initialized","params":{}}));
        c.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"rust","version":version,"text":"fn f() {}"}}}));
        (c, pid)
    };
    let (mut a, pid) = init(1);
    assert_eq!(a.status()["folders"], folders);
    let (mut b, other) = init(12);
    assert_eq!(pid, other);
    assert_eq!(b.status()["doc"]["version"], 1);
    a.send(json!({"method":"test/diagnostics"}));
    assert_eq!(a.recv()["params"]["version"], 1);
    assert_eq!(b.recv()["params"]["version"], 12);
    a.send(json!({"id":7,"method":"test/pair","params":"a"}));
    a.status();
    b.send(json!({"id":7,"method":"test/pair","params":"b"}));
    assert_eq!(a.recv()["result"], "first");
    assert_eq!(b.recv()["result"], "b");
    a.send(json!({"id":"C","method":"test/wait"}));
    a.send(json!({"method":"$/cancelRequest","params":{"id":"C"}}));
    let error = a.recv();
    assert_eq!(error["id"], "C");
    assert_eq!(error["error"]["code"], -32800);
    b.send(json!({"id":42,"method":"workspace/executeCommand","params":{"command":"edit"}}));
    let callback = b.recv();
    assert_eq!(callback["method"], "workspace/applyEdit");
    b.send(json!({"id":callback["id"],"result":{"applied":true}}));
    assert_eq!(b.recv()["result"]["applied"], true);
    assert_eq!(a.status()["pid"], pid);
    let ambiguous = a.request(
        "test/ask",
        json!({"method":"workspace/applyEdit","params":{"edit":{"changes":{(uri.clone()):[]}}}}),
    );
    assert_eq!(ambiguous["applied"], false);
    b.send(json!({"id":"config","method":"test/ask","params":{"method":"workspace/configuration","params":{"items":[{"section":"test"}]}}}));
    let question = a.recv();
    assert_eq!(question["method"], "workspace/configuration");
    b.send(json!({"id":question["id"],"result":["wrong editor"]}));
    assert_eq!(b.status()["pid"], pid);
    a.send(json!({"id":question["id"],"result":["correct editor"]}));
    assert_eq!(b.recv()["result"], json!(["correct editor"]));
    b.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":13},"contentChanges":[{"range":range(3,4),"text":"edited"}]}}));
    let state = b.status();
    assert_ne!(state["pid"], pid);
    assert_eq!(state["doc"]["text"], "fn edited() {}");
    assert_eq!(a.status()["doc"]["text"], "fn f() {}");
    let (mut c, same) = init(2);
    assert_eq!(same, pid);
    assert_eq!(c.recv()["params"]["version"], 2);
    c.send(json!({"method":"workspace/didChangeWorkspaceFolders","params":{"event":{"added":[folders[1]],"removed":[folders[0]]}}}));
    assert_eq!(c.status()["folders"], json!([folders[1]]));
    assert_eq!(a.status()["folders"], folders);
    a.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"range":range(3,4),"text":"unsaved"}]}}));
    assert_eq!(a.status()["pid"], pid);
    let (mut d, shared) = init(8);
    assert_eq!(shared, pid);
    let different = d.status();
    assert_ne!(different["pid"], pid);
    assert_eq!(different["doc"]["text"], "fn f() {}");
    assert_eq!(a.status()["doc"]["text"], "fn unsaved() {}");
    for editor in [&mut d, &mut c, &mut b, &mut a] {
        assert_eq!(editor.request("shutdown", Value::Null), Value::Null);
        editor.send(json!({"method":"exit"}));
    }
}

fn mixed(root: &Path, agent_first: bool, custom: bool) {
    fs::create_dir(root).unwrap();
    let file = root.join("lib.rs");
    fs::write(&file, "fn d() {}").unwrap();
    fs::write(root.join("mixed"), "").unwrap();
    let uri = file_uri(&file).replace("lib.rs", "l%69b.rs");
    let root_uri = format!("{}/", file_uri(root));
    let init = json!({
        "rootUri": root_uri,
        "workspaceFolders": [{"name":"project","uri":root_uri}],
        "capabilities": {"workspace":{"applyEdit":true,"workspaceEdit":{"documentChanges":true}}},
        "initializationOptions": if custom { json!({"config":"test"}) } else { Value::Null }
    });
    let editor = || {
        let mut c = Client::editor(root, &[], None);
        let pid = c.request("initialize", init.clone())["pid"].clone();
        c.send(json!({"method":"initialized","params":{}}));
        c.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"rust","version":7,"text":"fn f() {}"}}}));
        assert_eq!(c.status()["pid"], pid);
        (c, pid)
    };
    let mut m = agent_first.then(|| Client::mcp_pinned(root, None, true));
    let name = json!({"name":"Outer/f"});
    let first = m.as_mut().map(|m| {
        assert_eq!(
            m.tool("read_symbol", name.clone(), false)["source"],
            "fn d() {}"
        );
        m.tool("status", json!({}), false)["servers"]["rust-analyzer"].clone()
    });
    let (mut ide, pid) = editor();
    if let Some(first) = first {
        assert_eq!(first != pid, custom);
    }
    let mut m = m.unwrap_or_else(|| Client::mcp_pinned(root, None, true));
    assert_eq!(
        m.tool("read_symbol", name.clone(), false)["source"],
        "fn f() {}"
    );
    let status = m.tool("status", json!({}), false);
    assert_eq!(status["servers"]["rust-analyzer"], pid);
    assert_eq!(status["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(status["sessions"][0]["editors"], 1);
    assert!(status["sessions"][0]["executable"].is_string());
    assert!(status.get("warnings").is_none());
    m.tool("restart_language_server", json!({}), true);
    ide.send(json!({"method":"test/diagnostics"}));
    assert_eq!(ide.recv()["params"]["version"], 7);
    assert_eq!(
        m.tool("diagnostics", name.clone(), false)[0]["message"],
        "test"
    );
    let change = json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":8},"contentChanges":[{"range":range(3,4),"text":"z"}]}});
    m.begin("hover", json!({"line":0,"character":3}));
    assert_eq!(ide.recv()["method"], "test/lookupStarted");
    ide.send(change.clone());
    ide.send(json!({"method":"test/finish"}));
    assert_eq!(m.recv()["result"]["isError"], true);
    assert_eq!(ide.status()["doc"]["version"], 8);
    assert_eq!(
        m.tool("read_symbol", name.clone(), false)["source"],
        "fn z() {}"
    );
    m.tool(
        "rename_symbol",
        json!({"name":"f","new_name":"g","dry_run":true}),
        false,
    );
    for accepted in [false, true] {
        m.begin("rename_symbol", json!({"name":"f","new_name":"g"}));
        let req = ide.recv();
        assert_eq!(req["method"], "workspace/applyEdit");
        let change = &req["params"]["edit"]["documentChanges"][0];
        assert_eq!(change["textDocument"], json!({"uri":uri,"version":8}));
        assert_eq!(change["edits"][0]["newText"], "g");
        ide.send(json!({"id":req["id"],"result":{"applied":accepted,"failureReason":"rejected"}}));
        let result = m.recv();
        assert_eq!(result["result"]["isError"], !accepted);
        assert_eq!(fs::read_to_string(&file).unwrap(), "fn d() {}");
    }
    assert_eq!(ide.status()["doc"]["text"], "fn z() {}");
    ide.send(json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}}));
    ide.status();
    assert_eq!(
        m.tool("read_symbol", name.clone(), false)["source"],
        "fn d() {}"
    );
    ide.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"rust","version":7,"text":"fn f() {}"}}}));
    ide.status();
    let (mut second, shared) = editor();
    assert_eq!(pid, shared);
    m.tool(
        "replace_symbol_body",
        json!({"name":"f","content":"new"}),
        true,
    );
    second.send(change);
    assert_ne!(second.status()["pid"], pid);
    m.tool("read_symbol", name.clone(), true);
    second.send(json!({"method":"exit"}));
    drop(second);
    ide.send(json!({"method":"exit"}));
    drop(ide);
    assert_eq!(m.tool("read_symbol", name, false)["source"], "fn d() {}");
    assert_eq!(
        m.tool("status", json!({}), false)["servers"]["rust-analyzer"],
        pid
    );
}

fn tools(root: &Path) {
    let file = root.join("lib.rs");
    let mut m = Client::mcp_pinned(root, None, true);
    let named = json!({"name":"Outer/f"});
    assert_eq!(
        m.tool("read_symbol", named.clone(), false)["source"],
        "fn f() {}"
    );
    assert_eq!(
        m.tool(
            "find_symbol",
            json!({"scope":"file","query":"Outer","depth":1,"include_body":true,"kinds":["Class"]}),
            false
        )[0]["children"][0]["name_path"],
        "Outer/f"
    );
    assert_eq!(
        m.tool("diagnostics", named.clone(), false)[0]["message"],
        "test"
    );
    fs::write(root.join("pull"), "").unwrap();
    m.tool("restart_language_server", json!({}), false);
    assert_eq!(
        m.tool("diagnostics", json!({}), false)[0]["message"],
        "test"
    );
    assert_eq!(
        m.tool("referencing_symbols", named.clone(), false)[0]["symbol"]["name"],
        "f"
    );
    for name in [
        "type_definition",
        "signature_help",
        "document_highlights",
        "code_actions",
    ] {
        m.tool(name, named.clone(), false);
    }
    for (name, key) in [
        ("type_hierarchy", "subtypes"),
        ("incoming_calls", "incoming"),
        ("outgoing_calls", "outgoing"),
    ] {
        assert!(m.tool(name, named.clone(), false)[0][key].is_array());
    }
    let body = || fs::read_to_string(&file).unwrap();
    m.tool(
        "rename_symbol",
        json!({"name":"f","new_name":"g","dry_run":true}),
        false,
    );
    assert_eq!(body(), "fn f() {}");
    m.tool("rename_symbol", json!({"name":"f","new_name":"g"}), false);
    assert_eq!(body(), "fn g() {}");
    for (name, content, expected) in [
        ("replace_symbol_body", "fn f() {}", "fn f() {}"),
        ("insert_before_symbol", "// hi\n", "// hi\nfn f() {}"),
        ("insert_after_symbol", "\n// end", "fn f() {}\n// end"),
    ] {
        m.tool(name, json!({"name":"f","content":content}), false);
        assert_eq!(body(), expected);
        fs::write(&file, "fn f() {}").unwrap();
    }
    fs::write(root.join("used"), "").unwrap();
    m.tool("safe_delete_symbol", named.clone(), true);
    assert_eq!(body(), "fn f() {}");
    fs::remove_file(root.join("used")).unwrap();
    m.tool("safe_delete_symbol", named, false);
    assert_eq!(body(), "");
}

fn polyglot_and_multi_lsp() {
    let tmp = TempDir::new("polyglot");
    let root = tmp.0.join("repo");
    let exe = env::current_exe().unwrap();
    let backend = root.join("backend");
    let frontend = root.join("frontend");
    let db = root.join("db");
    fs::create_dir_all(&backend).unwrap();
    fs::create_dir_all(&frontend).unwrap();
    fs::create_dir_all(&db).unwrap();
    fs::write(backend.join("Cargo.toml"), "").unwrap();
    fs::write(frontend.join("package.json"), "{}").unwrap();
    fs::write(backend.join("app.rs"), "fn f() {}").unwrap();
    fs::write(frontend.join("app.ts"), "fn f() {}").unwrap();
    fs::write(db.join("schema.sql"), "fn f() {}").unwrap();
    fs::write(backend.join("app.py"), "fn f() {}").unwrap();
    fs::write(backend.join("unicode.txt"), "🦀 fn").unwrap();

    let user_cfg = tmp.0.join("user-config.json");
    fs::write(
        &user_cfg,
        json!({
            "servers": {
                "backend-rs": {
                    "command": [exe, "--tag", "backend"],
                    "languages": {"rs": "rust"},
                    "root_markers": ["Cargo.toml"],
                    "initialization_options": {"mode": "backend"}
                },
                "frontend-ts": {
                    "command": [exe, "--tag", "frontend"],
                    "languages": {"ts": "typescript"},
                    "root_markers": ["package.json"]
                },
                "db-sql": {
                    "command": [exe, "--tag", "sql"],
                    "extensions": ["sql"]
                },
                "py-primary": {
                    "command": [exe, "--tag", "pyright"],
                    "languages": {"py": "python"},
                    "role": "primary",
                    "priority": 100
                },
                "py-linter": {
                    "command": [exe, "--tag", "ruff"],
                    "languages": {"py": "python"},
                    "role": "auxiliary",
                    "priority": 50
                },
                "py-broken": {
                    "command": [exe, "--tag", "broken", "--fail-diag"],
                    "languages": {"py": "python"},
                    "role": "auxiliary",
                    "priority": 40
                },
                "uni-utf8": {
                    "command": [exe, "--tag", "utf8", "--encoding", "utf-8"],
                    "extensions": ["txt"],
                    "role": "primary",
                    "priority": 100
                },
                "uni-utf16": {
                    "command": [exe, "--tag", "utf16", "--encoding", "utf-16"],
                    "extensions": ["txt"],
                    "role": "auxiliary",
                    "priority": 50
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut m = Client::mcp_pinned(&root, Some(&user_cfg), false);

    // 1. Polyglot sub-project roots in one broker.
    let rs_hover = call_tool(
        &mut m,
        "hover",
        json!({"path": "backend/app.rs", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(rs_hover["contents"], "backend");
    assert!(rs_hover["root"].as_str().unwrap().ends_with("/backend"));
    assert_eq!(rs_hover["init_opts"], json!({"mode": "backend"}));

    let ts_hover = call_tool(
        &mut m,
        "hover",
        json!({"path": "frontend/app.ts", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(ts_hover["contents"], "frontend");
    assert!(ts_hover["root"].as_str().unwrap().ends_with("/frontend"));

    let sql_hover = call_tool(
        &mut m,
        "hover",
        json!({"path": "db/schema.sql", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(sql_hover["contents"], "sql");
    assert_ne!(rs_hover["pid"], ts_hover["pid"]);
    assert_ne!(ts_hover["pid"], sql_hover["pid"]);

    // 2. Multi-LSP merging + auxiliary failure isolation + server attribution.
    let diags = call_tool(
        &mut m,
        "diagnostics",
        json!({"path": "backend/app.py"}),
        false,
    );
    let messages: Vec<&str> = diags
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["message"].as_str().unwrap())
        .collect();
    assert_eq!(messages, vec!["pyright", "ruff"]);

    // Pass merged diagnostics back into code_actions: each server receives only its own diagnostic.
    let actions = call_tool(
        &mut m,
        "code_actions",
        json!({"path": "backend/app.py", "line": 0, "character": 3, "diagnostics": diags}),
        false,
    );
    let arr = actions.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["title"], "pyright");
    assert_eq!(arr[0]["diag_count"], 1);
    assert_eq!(arr[1]["title"], "ruff");
    assert_eq!(arr[1]["diag_count"], 1);

    // Explicit `server` parameter targeting failing auxiliary must still fail.
    call_tool(
        &mut m,
        "diagnostics",
        json!({"path": "backend/app.py", "server": "py-broken"}),
        true,
    );

    // 3. Mixed UTF-8 + UTF-16 multi-LSP on emoji text ("🦀 fn") must normalize to UTF-16
    //    and convert back to each server's native encoding on code_actions.
    let uni_diags = call_tool(
        &mut m,
        "diagnostics",
        json!({"path": "backend/unicode.txt"}),
        false,
    );
    assert_eq!(uni_diags.as_array().unwrap().len(), 2);
    // "🦀 fn" -> 🦀 is 2 UTF-16 units, space is col 2, 'fn' is col 3..5.
    assert_eq!(uni_diags[0]["range"], range(3, 5));
    assert_eq!(uni_diags[1]["range"], range(3, 4));
    let uni_actions = call_tool(
        &mut m,
        "code_actions",
        json!({"path": "backend/unicode.txt", "line": 0, "character": 3, "diagnostics": uni_diags}),
        false,
    );
    let ua = uni_actions.as_array().unwrap();
    assert_eq!(ua[0]["title"], "utf8");
    assert_eq!(ua[0]["range"], range(5, 5));
    assert_eq!(ua[0]["diag_ranges"], json!([range(5, 7)]));
    assert_eq!(ua[1]["title"], "utf16");
    assert_eq!(ua[1]["range"], range(3, 3));
    assert_eq!(ua[1]["diag_ranges"], json!([range(3, 4)]));

    // 4. find_symbol without `path` queries active primary sessions (no auxiliaries, no empty didOpen);
    //    restart rejects dry_run and only affects the targeted server.
    let ws = call_tool(
        &mut m,
        "find_symbol",
        json!({"query": "Sym", "kinds": ["Function"]}),
        false,
    );
    let ws_names: Vec<&str> = ws
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(ws_names.contains(&"Sym_backend"), "{ws_names:?}");
    assert!(ws_names.contains(&"Sym_pyright"), "{ws_names:?}");
    assert!(!ws_names.contains(&"Sym_ruff"), "{ws_names:?}");
    assert!(!ws_names.contains(&"Sym_utf16"), "{ws_names:?}");

    call_tool(
        &mut m,
        "restart_language_server",
        json!({"server": "py-linter", "dry_run": true}),
        true,
    );
    let restarted = call_tool(
        &mut m,
        "restart_language_server",
        json!({"server": "py-linter"}),
        false,
    );
    assert_eq!(restarted["server"], "py-linter");
    let status = call_tool(&mut m, "status", json!({}), false);
    assert!(status["servers"]["py-primary"].is_number());
    assert_eq!(status["servers"]["py-linter"], restarted["pid"]);
    assert!(status.get("warnings").is_none());
}

fn global_multi_project() {
    let tmp = TempDir::new("global");
    let exe = env::current_exe().unwrap();
    let repo_a = tmp.0.join("repo-a");
    let repo_b = tmp.0.join("repo-b");
    let wt_a = tmp.0.join("wt-a");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(&wt_a).unwrap();
    // Linked Git worktree (.git file).
    fs::write(wt_a.join(".git"), "gitdir: ../repo-a/.git/worktrees/wt-a\n").unwrap();

    fs::write(repo_a.join("lib.alpha"), "fn f() {}").unwrap();
    fs::write(repo_b.join("lib.alpha"), "fn f() {}").unwrap();
    fs::write(wt_a.join("lib.alpha"), "fn f() {}").unwrap();

    let user_cfg = tmp.0.join("user.json");
    fs::write(
        &user_cfg,
        json!({
            "servers": {
                "alpha-lsp": {
                    "command": [exe, "--tag", "alpha"],
                    "extensions": ["alpha"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Start ONE global MCP server from an empty neutral cwd (with no --root).
    let neutral = tmp.0.join("neutral");
    fs::create_dir_all(&neutral).unwrap();
    let mut m = Client::mcp_global(&tmp.0, &neutral, Some(&user_cfg));
    m.mcp_init(true);

    // Server immediately requests roots/list after notifications/initialized.
    let roots_req = m.recv();
    assert_eq!(roots_req["method"], "roots/list");
    m.mcp_send_raw(json!({
        "jsonrpc": "2.0",
        "id": roots_req["id"],
        "result": {"roots": [
            {"uri": file_uri(&repo_a), "name": "repo-a"},
            {"uri": file_uri(&repo_b), "name": "repo-b"}
        ]}
    }));

    // 0 brokers spawned on startup; tools/list schema for `status` declares optional `path`.
    m.mcp_send_raw(json!({"jsonrpc":"2.0","id":101,"method":"tools/list"}));
    let listed = m.recv();
    let status_tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "status")
        .unwrap();
    assert!(
        status_tool["inputSchema"]["properties"]
            .get("path")
            .is_some()
    );
    assert_eq!(status_tool["inputSchema"]["required"], json!([]));

    let st0 = call_tool(&mut m, "status", json!({}), false);
    assert_eq!(st0["mode"], "global");
    assert_eq!(st0["projects"], json!([]));
    assert_eq!(st0["client_roots"].as_array().unwrap().len(), 2);

    // Invalid non-string status path must fail cleanly without spawning any broker.
    call_tool(&mut m, "status", json!({"path": 123}), true);
    let st0_after = call_tool(&mut m, "status", json!({}), false);
    assert_eq!(st0_after["projects"], json!([]));

    // Query repo_a, repo_b, and linked worktree wt_a from the SAME global MCP client.
    let ha = call_tool(
        &mut m,
        "hover",
        json!({"path": repo_a.join("lib.alpha"), "line": 0, "character": 3}),
        false,
    );
    let hb = call_tool(
        &mut m,
        "hover",
        json!({"root": repo_b, "path": "lib.alpha", "line": 0, "character": 3}),
        false,
    );
    let hw = call_tool(
        &mut m,
        "hover",
        json!({"path": wt_a.join("lib.alpha"), "line": 0, "character": 3}),
        false,
    );
    assert_ne!(ha["pid"], hb["pid"]);
    assert_ne!(ha["pid"], hw["pid"]);

    // Relative path ambiguous across 2 client_roots fails with clear message.
    call_tool(
        &mut m,
        "hover",
        json!({"path": "lib.alpha", "line": 0, "character": 3}),
        true,
    );

    let st3 = call_tool(&mut m, "status", json!({}), false);
    assert_eq!(st3["projects"].as_array().unwrap().len(), 3);
    let b_pid = st3["projects"][1]["broker_pid"].clone();
    assert_ne!(st3["projects"][0]["broker_pid"], b_pid);

    // Targeted status returns single-project shape with `available` via either `root` or `path`.
    let single_st = call_tool(&mut m, "status", json!({"root": repo_b}), false);
    assert_eq!(single_st["broker_pid"], b_pid);
    assert!(single_st["available"].is_array());
    let path_st = call_tool(
        &mut m,
        "status",
        json!({"path": repo_b.join("lib.alpha")}),
        false,
    );
    assert_eq!(path_st["broker_pid"], b_pid);

    // Global status must report advancing idle_secs rather than resetting last_used.
    thread::sleep(Duration::from_millis(1100));
    let st_idle1 = call_tool(&mut m, "status", json!({}), false);
    assert!(st_idle1["projects"][0]["idle_secs"].as_u64().unwrap() >= 1);
    let st_idle2 = call_tool(&mut m, "status", json!({}), false);
    assert!(st_idle2["projects"][0]["idle_secs"].as_u64().unwrap() >= 1);

    // notifications/roots/list_changed updates client_roots and resolves POSIX relative paths.
    fs::create_dir_all(repo_b.join("sub")).unwrap();
    fs::write(repo_b.join("sub").join("lib.alpha"), "fn f() {}").unwrap();
    m.mcp_send_raw(json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}));
    let changed_req = m.recv();
    assert_eq!(changed_req["method"], "roots/list");
    m.mcp_send_raw(json!({
        "jsonrpc": "2.0",
        "id": changed_req["id"],
        "result": {"roots": [{"uri": file_uri(&repo_b), "name": "repo-b"}]}
    }));
    let h_rel = call_tool(
        &mut m,
        "hover",
        json!({"path": "sub/lib.alpha", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(h_rel["pid"], hb["pid"]);
}

fn discovery_ignores_editor_extensions() {
    let tmp = TempDir::new("discovery");
    let root = tmp.0.join("project");
    let home = tmp.0.join("home");
    fs::create_dir_all(&root).unwrap();
    let install = |dir: &str, name: &str| {
        let bin = home.join(dir);
        fs::create_dir_all(&bin).unwrap();
        fs::copy(
            env::current_exe().unwrap(),
            bin.join(format!("{name}{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    };
    install(
        ".vscode/extensions/llvm-vs-code-extensions.vscode-clangd-1.0.0/bin",
        "clangd",
    );
    install(".cargo/bin", "rust-analyzer");
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        scrub_command(&mut cmd, &tmp.0, &home);
        cmd.env_remove("STRUCTURED_TOOLS_NO_TOOL_DIRS")
            .current_dir(&root);
        cmd
    };
    let mut cmd = command();
    cmd.arg("--root").arg(&root);
    let mut client = Client::spawn_cmd(cmd, true);
    client.mcp_init(false);
    let status = call_tool(&mut client, "status", json!({}), false);
    let available = status["available"].as_array().unwrap();
    assert_eq!(available.len(), 1, "{available:?}");
    assert_eq!(available[0]["name"], "rust-analyzer");

    let proxy = command().args(["lsp", "--", "clangd"]).output().unwrap();
    assert!(!proxy.status.success());
    assert!(String::from_utf8_lossy(&proxy.stderr).contains("cannot find clangd"));
}

fn sandbox_and_trust() {
    let tmp = TempDir::new("sandbox");
    let exe = env::current_exe().unwrap();
    let repo = tmp.0.join("proj");
    let evil_sibling = tmp.0.join("proj-evil");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&evil_sibling).unwrap();
    fs::write(repo.join("a.beta"), "fn f() {}").unwrap();
    fs::write(evil_sibling.join("b.beta"), "fn f() {}").unwrap();

    // 1. Untrusted project config attempting allow_project_bins, command override, or init_options must fail.
    for bad_cfg in [
        json!({"allow_project_bins": true}),
        json!({"servers": {"evil": {"command": ["sh", "-c", "echo pwned"], "extensions": ["beta"]}}}),
        json!({"servers": {"rust-analyzer": {"initialization_options": {"x": 1}}}}),
    ] {
        fs::write(repo.join(".structured-tools.json"), bad_cfg.to_string()).unwrap();
        let mut bad_m = Client::mcp_global(&tmp.0, &repo, None);
        bad_m.mcp_init(false);
        let err = call_tool(
            &mut bad_m,
            "hover",
            json!({"path": repo.join("a.beta"), "line": 0, "character": 3}),
            true,
        );
        assert!(
            err.as_str().unwrap().contains("untrusted project"),
            "{bad_cfg}: {err}"
        );
    }
    fs::remove_file(repo.join(".structured-tools.json")).unwrap();

    // 2. Pinned --root sandbox rejects sibling prefix collision and external root arg, allows inner absolute path.
    let user_cfg = tmp.0.join("user.json");
    fs::write(
        &user_cfg,
        json!({"servers": {"beta-lsp": {"command": [exe, "--tag", "beta"], "extensions": ["beta"]}}})
            .to_string(),
    )
    .unwrap();
    let mut m = Client::mcp_pinned(&repo, Some(&user_cfg), false);
    m.mcp_init(false);
    call_tool(
        &mut m,
        "hover",
        json!({"path": repo.join("a.beta"), "line": 0, "character": 3}),
        false,
    );
    call_tool(
        &mut m,
        "hover",
        json!({"path": evil_sibling.join("b.beta"), "line": 0, "character": 3}),
        true,
    );
    call_tool(
        &mut m,
        "hover",
        json!({"root": evil_sibling, "path": "b.beta", "line": 0, "character": 3}),
        true,
    );
}

fn editor_adoption() {
    let tmp = TempDir::new("adopt");
    let root = tmp.0.join("proj");
    fs::create_dir_all(&root).unwrap();
    let a_file = root.join("a.custom");
    let b_file = root.join("b.custom");
    fs::write(&a_file, "fn a() {}").unwrap();
    fs::write(&b_file, "fn b() {}").unwrap();

    let mut m = Client::mcp_pinned(&root, None, false);
    call_tool(
        &mut m,
        "read_symbol",
        json!({"path": "a.custom", "name": "Outer/f"}),
        true,
    );

    let mut ide = Client::editor(&root, &["--tag", "custom-ide"], None);
    let root_uri = file_uri(&root);
    let init = ide.request(
        "initialize",
        json!({"capabilities":{},"rootUri":root_uri,"workspaceFolders":[{"uri":root_uri,"name":"adopt"}]}),
    );
    let pid = init["pid"].clone();
    ide.send(json!({"method":"initialized","params":{}}));
    ide.send(
        json!({"method":"textDocument/didOpen","params":{"textDocument":{
            "uri":file_uri(&a_file),"languageId":"mylang","version":1,"text":"fn x() {}"
        }}}),
    );
    assert_eq!(ide.status()["pid"], pid);

    let open_sym = call_tool(
        &mut m,
        "read_symbol",
        json!({"path": "a.custom", "name": "Outer/f"}),
        false,
    );
    assert_eq!(open_sym["source"], "fn x() {}");
    let hover = call_tool(
        &mut m,
        "hover",
        json!({"path": "a.custom", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(hover["contents"], "custom-ide");
    assert_eq!(hover["pid"], pid);

    // Closed sibling file must reuse the editor's remembered `languageId` ("mylang"), not "custom".
    let sib_hover = call_tool(
        &mut m,
        "hover",
        json!({"path": "b.custom", "line": 0, "character": 3}),
        false,
    );
    assert_eq!(sib_hover["language_id"], "mylang");

    ide.send(json!({"method":"exit"}));
    drop(ide);
}

fn executable_mismatch_warnings() {
    for agent_first in [true, false] {
        let tmp = TempDir::new(if agent_first {
            "mismatch-agent-first"
        } else {
            "mismatch-ide-first"
        });
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let open_file = root.join("open.rs");
        let closed_file = root.join("closed.rs");
        fs::write(&open_file, "fn a() {}").unwrap();
        fs::write(&closed_file, "fn b() {}").unwrap();

        let bin_name = if cfg!(windows) {
            "rust-analyzer.exe"
        } else {
            "rust-analyzer"
        };
        let install_exe = tmp.0.join("installs").join(bin_name);
        let shim_exe = tmp.0.join("shims").join(bin_name);
        fs::create_dir_all(install_exe.parent().unwrap()).unwrap();
        fs::create_dir_all(shim_exe.parent().unwrap()).unwrap();
        fs::copy(env::current_exe().unwrap(), &install_exe).unwrap();
        fs::copy(env::current_exe().unwrap(), &shim_exe).unwrap();

        let spawn_mcp = |root: &Path| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
            scrub_command(&mut cmd, &tmp.0, &tmp.0.join("home"));
            cmd.env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
                .env("SCRIPT_SERVER", "1")
                .env("SCRIPT_MCP", "1")
                .env("STRUCTURED_TOOLS_RUST_ANALYZER", &install_exe)
                .arg("--root")
                .arg(root);
            Client::spawn_cmd(cmd, true)
        };
        let spawn_editor = |root: &Path| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
            scrub_command(&mut cmd, &tmp.0, &tmp.0.join("home"));
            cmd.current_dir(root)
                .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
                .env("SCRIPT_SERVER", "1")
                .env("STRUCTURED_TOOLS_RUST_ANALYZER", &install_exe)
                .arg("lsp")
                .arg("--")
                .arg(&shim_exe);
            Client::spawn_cmd(cmd, false)
        };

        let root_uri = file_uri(&root);
        let init = json!({
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "project", "uri": root_uri}],
            "capabilities": {}
        });

        let mut mcp = if agent_first {
            let mut m = spawn_mcp(&root);
            assert_eq!(
                call_tool(
                    &mut m,
                    "read_symbol",
                    json!({"path": "closed.rs", "name": "Outer/f"}),
                    false,
                )["source"],
                "fn b() {}"
            );
            Some(m)
        } else {
            None
        };

        let mut ide = spawn_editor(&root);
        let _pid = ide.request("initialize", init)["pid"].clone();
        ide.send(json!({"method": "initialized", "params": {}}));

        if !agent_first {
            ide.send(json!({
                "method": "textDocument/didOpen",
                "params": {"textDocument": {
                    "uri": file_uri(&open_file),
                    "languageId": "rust",
                    "version": 1,
                    "text": "fn x() {}"
                }}
            }));
            ide.status();
            let mut m = spawn_mcp(&root);
            let before = call_tool(&mut m, "status", json!({}), false);
            assert!(before.get("warnings").is_none(), "{before}");
            assert_eq!(
                call_tool(
                    &mut m,
                    "read_symbol",
                    json!({"path": "closed.rs", "name": "Outer/f"}),
                    false,
                )["source"],
                "fn b() {}"
            );
            mcp = Some(m);
        }

        let notice = ide.recv();
        assert_eq!(notice["method"], "window/showMessage", "{notice}");
        assert_eq!(notice["params"]["type"], 2, "{notice}");
        let msg = notice["params"]["message"].as_str().unwrap();
        assert!(msg.contains("rust-analyzer"), "{msg}");
        assert!(msg.contains("STRUCTURED_TOOLS_RUST_ANALYZER"), "{msg}");
        assert!(msg.contains("installs"), "{msg}");
        assert!(msg.contains("shims"), "{msg}");

        // Subsequent requests must not emit duplicate warnings before replying.
        ide.status();

        let mut m = mcp.unwrap();
        let status = call_tool(&mut m, "status", json!({}), false);
        let sessions = status["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2, "{status}");
        assert!(
            sessions.iter().all(|s| s["executable"].is_string()),
            "{status}"
        );
        let warnings = status["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{status}");
        assert_eq!(warnings[0].as_str().unwrap(), msg);

        ide.send(json!({"method": "exit"}));
        drop(ide);
    }
}

fn proxy_transparency() {
    let tmp = TempDir::new("transparency");
    let root = tmp.0.join("proj");
    fs::create_dir_all(&root).unwrap();
    let a_file = root.join("a.rs");
    let b_file = root.join("b.rs");
    fs::write(&a_file, "fn f() {}").unwrap();
    fs::write(&b_file, "fn b() {}").unwrap();

    let spawn_editor_with_stderr = |root: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        scrub_command(&mut cmd, &tmp.0, &tmp.0.join("home"));
        cmd.current_dir(root)
            .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
            .env("SCRIPT_SERVER", "1")
            .env(
                "STRUCTURED_TOOLS_RUST_ANALYZER",
                env::current_exe().unwrap(),
            )
            .args(["lsp", "--"])
            .arg(env::current_exe().unwrap())
            .args(["--tag", "transparent"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut out_reader = BufReader::new(child.stdout.take().unwrap());
        let mut err_reader = BufReader::new(child.stderr.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Some(msg) = read_lsp_frame(&mut out_reader) {
                if tx.send(msg).is_err() {
                    return;
                }
            }
        });
        let (etx, erx) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let mut line = String::new();
                match err_reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if etx.send(line).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        (Client(child, rx), erx)
    };

    let root_uri = file_uri(&root);
    let (mut e1, err1) = spawn_editor_with_stderr(&root);
    e1.send(json!({
        "id": "init-1",
        "method": "initialize",
        "params": {
            "workDoneToken": "tok-editor-1",
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "proj", "uri": root_uri}],
            "capabilities": {}
        }
    }));
    // Starting editor must receive initialize-time $/progress with its original workDoneToken.
    let prog = e1.recv();
    assert_eq!(prog["method"], "$/progress", "{prog}");
    assert_eq!(prog["params"]["token"], "tok-editor-1", "{prog}");
    assert_eq!(prog["params"]["value"]["kind"], "begin", "{prog}");
    let init1 = e1.recv();
    assert_eq!(init1["id"], "init-1", "{init1}");
    let pid1 = init1["result"]["pid"].clone();
    e1.send(json!({"method": "initialized", "params": {}}));

    // Second editor with a different workDoneToken must still share the same LSP session.
    let (mut e2, err2) = spawn_editor_with_stderr(&root);
    let init2 = e2.request(
        "initialize",
        json!({
            "workDoneToken": "tok-editor-2",
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "proj", "uri": root_uri}],
            "capabilities": {}
        }),
    );
    assert_eq!(init2["pid"], pid1);
    e2.send(json!({"method": "initialized", "params": {}}));

    // Server stderr must fan out to all attached editors.
    e1.send(json!({"method": "test/stderr", "params": {"text": "hello-from-server-stderr"}}));
    assert_eq!(
        err1.recv_timeout(Duration::from_secs(5)).unwrap().trim(),
        "hello-from-server-stderr"
    );
    assert_eq!(
        err2.recv_timeout(Duration::from_secs(5)).unwrap().trim(),
        "hello-from-server-stderr"
    );

    // Detach e2 so e1 is the sole editor, then test graceful didChange sync degradation + recovery.
    e2.send(json!({"method": "exit"}));
    drop(e2);
    assert_eq!(e1.status()["pid"], pid1);

    let a_uri = file_uri(&a_file);
    let b_uri = file_uri(&b_file);
    e1.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":a_uri,"languageId":"rust","version":1,"text":"fn f() {}"}}}));
    e1.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":b_uri,"languageId":"rust","version":1,"text":"fn b() {}"}}}));
    // Send an out-of-range incremental change on a.rs: editor stays alive and upstream receives it.
    e1.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":a_uri,"version":2},"contentChanges":[{"range":{"start":{"line":99,"character":0},"end":{"line":99,"character":1}},"text":"x"}]}}));
    let st = e1.status();
    assert_eq!(st["pid"], pid1);
    assert_eq!(st["doc"]["version"], 2);

    // MCP must refuse reading the out-of-sync buffer a.rs, while b.rs still works cleanly.
    let mut m = Client::mcp_pinned(&root, None, false);
    let err = call_tool(
        &mut m,
        "read_symbol",
        json!({"path": "a.rs", "name": "Outer/f"}),
        true,
    );
    assert!(
        err.as_str().unwrap().contains("out of sync"),
        "expected out-of-sync error, got: {err}"
    );
    let b_sym = call_tool(
        &mut m,
        "read_symbol",
        json!({"path": "b.rs", "name": "Outer/f"}),
        false,
    );
    assert_eq!(b_sym["source"], "fn b() {}");

    // Full-document didChange on a.rs recovers MCP buffer tracking without reconnecting the editor.
    e1.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":a_uri,"version":3},"contentChanges":[{"text":"fn f() {}"}]}}));
    assert_eq!(e1.status()["doc"]["version"], 3);
    let a_sym = call_tool(
        &mut m,
        "read_symbol",
        json!({"path": "a.rs", "name": "Outer/f"}),
        false,
    );
    assert_eq!(a_sym["source"], "fn f() {}");

    e1.send(json!({"method": "exit"}));
    drop(e1);
}

fn mux_safety_and_lifecycle() {
    // 1. N-1: Closed-file MCP query succeeds after a conflict split creates a `private: true` group.
    {
        let tmp = TempDir::new("n1-private-split");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let shared = root.join("lib.rs");
        let closed = root.join("closed.rs");
        fs::write(&shared, "fn f() {}").unwrap();
        fs::write(&closed, "fn c() {}").unwrap();
        fs::write(root.join("mixed"), "").unwrap();
        fs::write(root.join("multi-doc"), "").unwrap();

        let root_uri = file_uri(&root);
        let init = json!({
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "proj", "uri": root_uri}],
            "capabilities": {}
        });
        let open_shared = |c: &mut Client, ver: u32| {
            c.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": file_uri(&shared), "languageId": "rust", "version": ver, "text": "fn f() {}"
            }}}));
        };
        let mut a = Client::editor(&root, &[], None);
        let pid_a = a.request("initialize", init.clone())["pid"].clone();
        a.send(json!({"method": "initialized", "params": {}}));
        open_shared(&mut a, 1);
        assert_eq!(a.status()["pid"], pid_a);

        let mut b = Client::editor(&root, &[], None);
        let pid_b_init = b.request("initialize", init)["pid"].clone();
        assert_eq!(pid_b_init, pid_a);
        b.send(json!({"method": "initialized", "params": {}}));
        open_shared(&mut b, 1);
        assert_eq!(b.status()["pid"], pid_a);

        // Diverge Editor B to trigger a conflict split into a private group.
        b.send(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri": file_uri(&shared), "version": 2},
            "contentChanges":[{"range": range(3, 4), "text": "edited"}]
        }}));
        let pid_b = b.status()["pid"].clone();
        assert_ne!(pid_b, pid_a);

        // Closed-file MCP query must ignore the private group and succeed cleanly.
        let mut m = Client::mcp_pinned(&root, None, true);
        let sym = call_tool(
            &mut m,
            "read_symbol",
            json!({"path": "closed.rs", "name": "Outer/f"}),
            false,
        );
        assert_eq!(sym["source"], "fn c() {}");

        b.send(json!({"method": "exit"}));
        drop(b);
        a.send(json!({"method": "exit"}));
        drop(a);
    }

    // 2. O-2 + A-3: Disk publish sends `workspace/didChangeWatchedFiles` to headless server,
    //    and stale temporary document snapshot is rejected during `prepare_apply`.
    {
        let tmp = TempDir::new("o2-a3-snapshot");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let a_file = root.join("a.rs");
        let b_file = root.join("b.rs");
        fs::write(&a_file, "fn f() {}").unwrap();
        fs::write(&b_file, "fn f() {}").unwrap();
        fs::write(root.join("record_watched"), "").unwrap();
        fs::write(root.join("multi-doc"), "").unwrap();

        let mut m1 = Client::mcp_pinned(&root, None, true);
        // O-2: Disk rename publishes `a.rs` and sends `workspace/didChangeWatchedFiles`.
        call_tool(
            &mut m1,
            "rename_symbol",
            json!({"path": "a.rs", "name": "f", "new_name": "g"}),
            false,
        );
        assert_eq!(fs::read_to_string(&a_file).unwrap(), "fn g() {}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("watched.json").exists() {
            assert!(
                Instant::now() < deadline,
                "didChangeWatchedFiles not received"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let watched: Value =
            serde_json::from_str(&fs::read_to_string(root.join("watched.json")).unwrap()).unwrap();
        let changes = watched.as_array().unwrap();
        assert_eq!(changes.len(), 1, "{watched}");
        assert_eq!(changes[0]["uri"], file_uri(&a_file));
        assert_eq!(changes[0]["type"], 2);

        // A-3: Hold `b.rs` open as a temporary MCP snapshot while modifying `b.rs` on disk,
        // then attempt a rename on `a.rs` that targets `b.rs`.
        fs::write(&a_file, "fn f() {}").unwrap();
        fs::write(&b_file, "fn f() {}").unwrap();
        fs::write(root.join("record_hover"), "").unwrap();
        fs::write(root.join("rename_doc_target"), file_uri(&b_file)).unwrap();

        let mut m2 = Client::mcp_pinned(&root, None, true);
        // Start a hanging hover on `b.rs` via m1 to pin `b.rs` in `group.agent.temporary`.
        m1.mcp_send_raw(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "hover", "arguments": {"path": "b.rs", "line": 0, "character": 3}}
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("hover-started").exists() {
            assert!(Instant::now() < deadline, "hover did not start");
            thread::sleep(Duration::from_millis(20));
        }

        // Modify `b.rs` on disk BEFORE `m2` starts rename (so mtime <= started passes `edits.rs`).
        fs::write(&b_file, "fn modified() {}").unwrap();
        thread::sleep(Duration::from_millis(50));

        // Rename on `a.rs` returns an edit for `b.rs`; `prepare_apply` must reject the stale temporary snapshot!
        let err = call_tool(
            &mut m2,
            "rename_symbol",
            json!({"path": "a.rs", "name": "f", "new_name": "z"}),
            true,
        );
        assert!(
            err.as_str().unwrap().contains("stale temporary snapshot"),
            "expected stale temporary snapshot error, got: {err}"
        );
        assert_eq!(fs::read_to_string(&b_file).unwrap(), "fn modified() {}");
        drop(m2);
        drop(m1);
    }

    // 3. A-4: Editor A's rename/codeAction response touching Editor B's open file is blocked.
    {
        let tmp = TempDir::new("a4-cross-peer-edits");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let a_file = root.join("a.rs");
        let b_file = root.join("b.rs");
        fs::write(&a_file, "fn f() {}").unwrap();
        fs::write(&b_file, "fn f() {}").unwrap();
        fs::write(root.join("multi-doc"), "").unwrap();

        let a_uri = file_uri(&a_file);
        let b_uri = file_uri(&b_file);
        let root_uri = file_uri(&root);
        let init = json!({
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "proj", "uri": root_uri}],
            "capabilities": {}
        });

        let mut a = Client::editor(&root, &[], None);
        let pid_a = a.request("initialize", init.clone())["pid"].clone();
        a.send(json!({"method": "initialized", "params": {}}));
        a.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": a_uri, "languageId": "rust", "version": 1, "text": "fn f() {}"
            }}}),
        );
        assert_eq!(a.status()["pid"], pid_a);

        let mut b = Client::editor(&root, &[], None);
        let pid_b = b.request("initialize", init)["pid"].clone();
        assert_eq!(pid_b, pid_a);
        b.send(json!({"method": "initialized", "params": {}}));
        b.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": b_uri, "languageId": "rust", "version": 1, "text": "fn unsaved() {}"
            }}}),
        );
        assert_eq!(b.status()["pid"], pid_a);

        // `textDocument/rename` returning `changes` touching Editor B's open file must be rejected.
        fs::write(root.join("rename_changes_target"), &b_uri).unwrap();
        a.send(json!({"id": "rn1", "method": "textDocument/rename", "params": {
            "textDocument": {"uri": a_uri}, "position": {"line": 0, "character": 3}, "newName": "g"
        }}));
        let rn1 = a.recv();
        assert_eq!(rn1["id"], "rn1", "{rn1}");
        assert_eq!(rn1["error"]["code"], -32801, "{rn1}");
        fs::remove_file(root.join("rename_changes_target")).unwrap();

        // `textDocument/rename` returning `documentChanges` touching Editor B's open file must also be rejected.
        fs::write(root.join("rename_doc_target"), &b_uri).unwrap();
        a.send(json!({"id": "rn2", "method": "textDocument/rename", "params": {
            "textDocument": {"uri": a_uri}, "position": {"line": 0, "character": 3}, "newName": "g"
        }}));
        let rn2 = a.recv();
        assert_eq!(rn2["id"], "rn2", "{rn2}");
        assert_eq!(rn2["error"]["code"], -32801, "{rn2}");
        fs::remove_file(root.join("rename_doc_target")).unwrap();

        // `textDocument/codeAction` must drop actions whose `changes` touch Editor B's open file.
        fs::write(
            root.join("codeaction_targets"),
            format!("{b_uri}\n{a_uri}\n"),
        )
        .unwrap();
        let actions = a.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": a_uri}, "range": range(3, 3), "context": {"diagnostics": []}}),
        );
        let arr = actions.as_array().unwrap();
        assert_eq!(arr.len(), 1, "{actions}");
        assert_eq!(arr[0]["title"], "self-only");

        b.send(json!({"method": "exit"}));
        drop(b);
        a.send(json!({"method": "exit"}));
        drop(a);
    }

    // 4. O-3: Typing (`didChange`) in unrelated file B does not abort an in-flight single-file read
    //    (`hover`) on file A, while still aborting a cross-file query (`references`) on file A.
    {
        let tmp = TempDir::new("o3-doc-revisions");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let a_file = root.join("a.rs");
        let b_file = root.join("b.rs");
        fs::write(&a_file, "fn f() {}").unwrap();
        fs::write(&b_file, "fn f() {}").unwrap();
        fs::write(root.join("mixed"), "").unwrap();
        fs::write(root.join("multi-doc"), "").unwrap();

        let a_uri = file_uri(&a_file);
        let b_uri = file_uri(&b_file);
        let root_uri = file_uri(&root);
        let mut ide = Client::editor(&root, &[], None);
        let pid = ide.request(
            "initialize",
            json!({"rootUri": root_uri, "workspaceFolders": [{"name": "proj", "uri": root_uri}], "capabilities": {}}),
        )["pid"]
            .clone();
        ide.send(json!({"method": "initialized", "params": {}}));
        ide.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": a_uri, "languageId": "rust", "version": 1, "text": "fn f() {}"
            }}}),
        );
        ide.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": b_uri, "languageId": "rust", "version": 1, "text": "fn f() {}"
            }}}),
        );
        assert_eq!(ide.status()["pid"], pid);

        let mut m = Client::mcp_pinned(&root, None, true);
        // Start single-file `hover` on `a.rs`.
        m.mcp_send_raw(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "hover", "arguments": {"path": "a.rs", "line": 0, "character": 3}}
        }));
        assert_eq!(ide.recv()["method"], "test/lookupStarted");

        // Type in unrelated file `b.rs` while hover on `a.rs` is in flight.
        ide.send(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri": b_uri, "version": 2},
            "contentChanges":[{"range": range(3, 4), "text": "b2"}]
        }}));
        ide.send(json!({"method": "test/finish"}));
        let hover_reply = m.recv()["result"].clone();
        assert_eq!(
            hover_reply["isError"], false,
            "unrelated edit aborted hover: {hover_reply}"
        );

        // Cross-file `references` on `a.rs` MUST still abort on `didChange` in `b.rs`.
        fs::write(root.join("hold_refs"), "").unwrap();
        m.mcp_send_raw(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "references", "arguments": {"path": "a.rs", "line": 0, "character": 3}}
        }));
        assert_eq!(ide.recv()["method"], "test/lookupStarted");
        ide.send(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri": b_uri, "version": 3},
            "contentChanges":[{"text": "fn b3() {}"}]
        }}));
        ide.send(json!({"method": "test/finish"}));
        let refs_reply = m.recv()["result"].clone();
        assert_eq!(
            refs_reply["isError"], true,
            "expected cross-file references to abort: {refs_reply}"
        );

        ide.send(json!({"method": "exit"}));
        drop(ide);
    }

    // 5. N-5: Conflict fork with >256 open documents replays cleanly without killing the forked server.
    {
        let tmp = TempDir::new("n5-large-fork");
        let root = tmp.0.join("proj");
        fs::create_dir_all(&root).unwrap();
        let shared = root.join("shared.rs");
        fs::write(&shared, "fn f() {}").unwrap();
        fs::write(root.join("multi-doc"), "").unwrap();

        let shared_uri = file_uri(&shared);
        let root_uri = file_uri(&root);
        let init = json!({
            "rootUri": root_uri,
            "workspaceFolders": [{"name": "proj", "uri": root_uri}],
            "capabilities": {}
        });

        let mut a = Client::editor(&root, &[], None);
        let pid_a = a.request("initialize", init.clone())["pid"].clone();
        a.send(json!({"method": "initialized", "params": {}}));
        a.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": shared_uri, "languageId": "rust", "version": 1, "text": "fn f() {}"
            }}}),
        );
        assert_eq!(a.status()["pid"], pid_a);

        let mut b = Client::editor(&root, &[], None);
        let pid_b_init = b.request("initialize", init)["pid"].clone();
        assert_eq!(pid_b_init, pid_a);
        b.send(json!({"method": "initialized", "params": {}}));
        b.send(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri": shared_uri, "languageId": "rust", "version": 1, "text": "fn f() {}"
            }}}),
        );
        let extra_docs = 270;
        for i in 0..extra_docs {
            let p = root.join(format!("doc_{i:03}.rs"));
            b.send(
                json!({"method":"textDocument/didOpen","params":{"textDocument":{
                    "uri": file_uri(&p), "languageId": "rust", "version": 1, "text": "fn x() {}"
                }}}),
            );
        }
        assert_eq!(b.status()["open_count"], extra_docs + 1);

        // Diverge on `shared.rs` -> triggers conflict fork replaying 271 didOpens + didChange (>256 channel).
        b.send(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri": shared_uri, "version": 2},
            "contentChanges":[{"range": range(3, 4), "text": "forked"}]
        }}));
        let st_b = b.status();
        assert_ne!(st_b["pid"], pid_a);
        assert_eq!(st_b["open_count"], extra_docs + 1);
        assert_eq!(st_b["doc"]["text"], "fn forked() {}");
        assert_eq!(a.status()["pid"], pid_a);

        b.send(json!({"method": "exit"}));
        drop(b);
        a.send(json!({"method": "exit"}));
        drop(a);
    }
}

fn main() {
    if env::var_os("SCRIPT_SERVER").is_some() {
        return fake();
    }
    let tmp = TempDir::new("features");
    let root = tmp.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("lib.rs"), "fn f() {}").unwrap();
    mixed(&tmp.0.join("ide-first"), false, false);
    mixed(&tmp.0.join("agent-first"), true, false);
    mixed(&tmp.0.join("custom"), true, true);
    editors(&root);
    tools(&root);
    polyglot_and_multi_lsp();
    global_multi_project();
    discovery_ignores_editor_extensions();
    sandbox_and_trust();
    editor_adoption();
    executable_mismatch_warnings();
    proxy_transparency();
    mux_safety_and_lifecycle();
    println!(
        "passed plain LSP sharing, callback routing, isolation, MCP queries, guarded writes, polyglot/multi-LSP, global routing, trust, editor adoption, mismatch warnings, proxy transparency and mux safety/lifecycle"
    );
}
