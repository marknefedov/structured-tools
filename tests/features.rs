//! End-to-end tests for MCP tools and ordinary editor stdio. This executable
//! also implements the test server, including reverse JSON-RPC requests.
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

fn file_uri(path: &Path) -> String {
    let s = path.to_str().unwrap().replace('\\', "/");
    let encoded: String = s
        .bytes()
        .map(|b| {
            if b == b' ' {
                "%20".into()
            } else {
                (b as char).to_string()
            }
        })
        .collect();
    if cfg!(windows) {
        format!("file:///{encoded}")
    } else {
        format!("file://{encoded}")
    }
}

fn send(out: &mut impl Write, mut msg: Value) {
    msg["jsonrpc"] = json!("2.0");
    let text = msg.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{text}", text.len()).unwrap();
    out.flush().unwrap();
}
fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut line = String::new();
    if input.read_line(&mut line).unwrap() == 0 {
        return None;
    }
    let n: usize = line
        .trim()
        .strip_prefix("Content-Length: ")
        .unwrap()
        .parse()
        .unwrap();
    line.clear();
    input.read_line(&mut line).unwrap();
    let mut data = vec![0; n];
    input.read_exact(&mut data).unwrap();
    Some(serde_json::from_slice(&data).unwrap())
}
fn range(start: u32, end: u32) -> Value {
    json!({"start":{"line":0,"character":start},"end":{"line":0,"character":end}})
}

fn fake() {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut doc = Value::Null;
    let mut folders = Value::Null;
    let mut waiting = Value::Null;
    let diagnostics = json!([{"message":"test","range":range(3,4)}]);
    while let Some(msg) = read(&mut input) {
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        let params = &msg["params"];
        let result = match method {
            "initialize" => {
                folders = params["workspaceFolders"].clone();
                json!({"capabilities":{"textDocumentSync":2,"diagnosticProvider":Path::new("pull").exists(),
                    "workspace":{"workspaceFolders":{"supported":true,"changeNotifications":true}}},"pid":std::process::id()})
            }
            "textDocument/didOpen" => {
                assert!(doc.is_null());
                doc = params["textDocument"].clone();
                if env::var_os("SCRIPT_MCP").is_some()
                    && !Path::new("pull").exists()
                    && !Path::new("mixed").exists()
                {
                    send(
                        &mut output,
                        json!({"method":"textDocument/publishDiagnostics","params":{"uri":doc["uri"],"version":doc["version"],"diagnostics":diagnostics}}),
                    );
                }
                continue;
            }
            "textDocument/didClose" => {
                doc = Value::Null;
                continue;
            }
            "textDocument/didChange" => {
                let change = &params["contentChanges"][0];
                assert_eq!(doc["text"], "fn f() {}");
                assert_eq!(change["range"], range(3, 4));
                doc["text"] = json!(format!("fn {}() {{}}", change["text"].as_str().unwrap()));
                doc["version"] = params["textDocument"]["version"].clone();
                continue;
            }
            "workspace/didChangeWorkspaceFolders" => {
                folders = params["event"]["added"].clone();
                continue;
            }
            "test/status" => json!({"pid":std::process::id(),"folders":folders,"doc":doc}),
            "test/diagnostics" => {
                send(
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
                send(&mut output, json!({"id":id,"result":params}));
                send(&mut output, json!({"id":waiting.take(),"result":"first"}));
                continue;
            }
            "textDocument/hover" => {
                waiting = id.clone();
                send(&mut output, json!({"method":"test/lookupStarted"}));
                continue;
            }
            "test/finish" => {
                send(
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
                send(
                    &mut output,
                    json!({"id":waiting.take(),"error":{"code":-32800,"message":"cancelled"}}),
                );
                continue;
            }
            "test/ask" => {
                waiting = id.clone();
                send(
                    &mut output,
                    json!({"id":"reverse","method":params["method"],"params":params["params"]}),
                );
                continue;
            }
            "workspace/executeCommand" => {
                waiting = id.clone();
                send(
                    &mut output,
                    json!({"id":"reverse","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}),
                );
                continue;
            }
            "" => {
                assert_eq!(id, "reverse");
                send(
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
            "textDocument/references" => {
                assert_eq!(params["position"]["character"], 3);
                let mut refs = vec![json!({"uri":doc["uri"],"range":range(3,4)})];
                if Path::new("used").exists() {
                    refs.push(json!({"uri":doc["uri"],"range":range(10,11)}));
                }
                json!(refs)
            }
            "textDocument/diagnostic" => json!({"kind":"full","items":diagnostics}),
            "textDocument/rename" => {
                json!({"documentChanges":[{"textDocument":{"uri":doc["uri"],"version":doc["version"]},"edits":[{"range":range(3,4),"newText":params["newName"]}]}]})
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
                assert_eq!(params["range"], range(3, 3));
                json!([])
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
        send(&mut output, json!({"id":id,"result":result}));
    }
}

struct Client(Child, Receiver<Value>);
impl Client {
    fn new(root: &Path, mcp: bool) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        let exe = env::current_exe().unwrap();
        cmd.env(
            if cfg!(windows) { "USERPROFILE" } else { "HOME" },
            root.parent().unwrap(),
        )
        .env(
            if cfg!(windows) { "TMP" } else { "TMPDIR" },
            root.parent().unwrap(),
        )
        .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
        .env("SCRIPT_SERVER", "1");
        cmd.env("STRUCTURED_TOOLS_RUST_ANALYZER", &exe);
        if mcp {
            cmd.arg("--root").arg(root).env("SCRIPT_MCP", "1");
        } else {
            cmd.args(["lsp", "--"]).arg(exe);
        }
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
                } else if let Some(msg) = read(&mut input) {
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
    fn recv(&self) -> Value {
        self.1
            .recv_timeout(Duration::from_secs(8))
            .expect("client stalled or exited")
    }
    fn send(&mut self, msg: Value) {
        send(self.0.stdin.as_mut().unwrap(), msg);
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
    fn begin(&mut self, name: &str, mut args: Value) {
        args["path"] = json!("lib.rs");
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        writeln!(self.0.stdin.as_mut().unwrap(), "{req}").unwrap();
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
        self.0.stdin.take();
        let _ = self.0.wait();
    }
}

fn editors(root: &Path) {
    let uri = file_uri(&root.join("lib.rs"));
    let folders = json!([{"name":"first","uri":format!("{}/", file_uri(root))},{"name":"second","uri":format!("{}/", file_uri(root.parent().unwrap()))}]);
    let init = |version: u32| {
        let mut c = Client::new(root, false);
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
    a.status(); // ordered barrier before the other client sends the same ID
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
    // A single writer retains the shared process. A subsequent conflicting
    // didOpen gets a separate view without changing that writer's buffer.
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
    let uri = file_uri(&file);
    // Editors may spell an existing file URI differently from the agent.
    let uri = uri.replace("lib.rs", "l%69b.rs");
    let root_uri = format!("{}/", file_uri(root));
    let init = json!({"rootUri":root_uri,"workspaceFolders":[{"name":"project","uri":root_uri}],
        "capabilities":{"workspace":{"applyEdit":true,"workspaceEdit":{"documentChanges":true}}},
        "initializationOptions":if custom{json!({"config":"test"})}else{Value::Null}});
    let editor = || {
        let mut c = Client::new(root, false);
        let pid = c.request("initialize", init.clone())["pid"].clone();
        c.send(json!({"method":"initialized","params":{}}));
        c.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"rust","version":7,"text":"fn f() {}"}}}));
        assert_eq!(c.status()["pid"], pid);
        (c, pid)
    };
    let mut m = agent_first.then(|| Client::new(root, true));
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
    let mut m = m.unwrap_or_else(|| Client::new(root, true));
    assert_eq!(
        m.tool("read_symbol", name.clone(), false)["source"],
        "fn f() {}"
    );
    let status = m.tool("status", json!({}), false);
    assert_eq!(status["servers"]["rust-analyzer"], pid);
    assert_eq!(status["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(status["sessions"][0]["editors"], 1);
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
    let mut m = Client::new(root, true);
    let named = json!({"name":"Outer/f"});
    assert_eq!(
        m.tool("read_symbol", named.clone(), false)["source"],
        "fn f() {}"
    );
    assert_eq!(
        m.tool(
            "find_symbol",
            json!({"scope":"file","query":"Outer","depth":1,"include_body":true,"kinds":[5]}),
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

fn main() {
    if env::var_os("SCRIPT_SERVER").is_some() {
        return fake();
    }
    let temp = env::temp_dir().join(format!(
        "structured-tools-features-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = temp.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("lib.rs"), "fn f() {}").unwrap();
    mixed(&temp.join("ide-first"), false, false);
    mixed(&temp.join("agent-first"), true, false);
    mixed(&temp.join("custom"), true, true);
    editors(&root);
    tools(&root);
    let _ = fs::remove_dir_all(&temp);
    println!(
        "passed plain LSP sharing, callback routing, isolation, MCP queries and guarded writes"
    );
}
