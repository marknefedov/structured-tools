use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Keep fake executables on the same volume as the driver for hard links.
        let base = if matches!(
            tag,
            "warnings" | "discovery" | "shims" | "passthrough" | "launchers"
        ) {
            driver().parent().unwrap().to_owned()
        } else {
            env::temp_dir()
        };
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!("st-{tag}-{n}-{}-{ns:x}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("home")).unwrap();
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

pub fn driver() -> PathBuf {
    env::current_exe().unwrap()
}
pub fn binary() -> PathBuf {
    env::var_os("STRUCTURED_TOOLS_TEST_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_structured-tools").into())
        .into()
}
pub fn command(root: &Path) -> Command {
    let mut cmd = launch(root, &binary());
    cmd.env("STRUCTURED_TOOLS_RUST_ANALYZER", driver());
    cmd
}
pub fn launch(root: &Path, exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    let state_root = root.parent().unwrap();
    let home = &state_root.join("home");
    cmd.env_clear();
    for k in [
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
    ] {
        if let Some(value) = env::var_os(k) {
            cmd.env(k, value);
        }
    }
    cmd.current_dir(root)
        .env("SCRIPT_SERVER", "1")
        .env("STRUCTURED_TOOLS_KEEP_WARM_SECS", "0")
        .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "12")
        .env("PATH", "")
        .env("STRUCTURED_TOOLS_NO_TOOL_DIRS", "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TMP", state_root)
        .env("TEMP", state_root)
        .env("TMPDIR", state_root)
        .env("APPDATA", state_root)
        .env("LOCALAPPDATA", state_root)
        .env("XDG_CONFIG_HOME", state_root)
        .env("XDG_DATA_HOME", state_root);
    cmd
}

pub fn file_uri(path: &Path) -> String {
    let raw = path.to_str().unwrap();
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    #[cfg(windows)]
    let raw = format!(
        "/{}{}",
        raw[..1].to_ascii_lowercase(),
        raw[1..].replace('\\', "/")
    );
    let mut out = String::from("file://");
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn write_lsp_frame(out: &mut impl Write, mut msg: Value) -> io::Result<()> {
    msg["jsonrpc"] = json!("2.0");
    let text = msg.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{text}", text.len())?;
    out.flush()
}

fn read_lsp_frame(input: &mut impl BufRead) -> Option<Value> {
    let mut header = String::new();
    if input.read_line(&mut header).unwrap() == 0 {
        return None;
    }
    let len = header.trim().strip_prefix("Content-Length: ").unwrap();
    let n = len.parse().unwrap();
    let mut blank = String::new();
    input.read_line(&mut blank).unwrap();
    assert!(blank.trim().is_empty());
    let mut data = vec![0; n];
    input.read_exact(&mut data).unwrap();
    Some(serde_json::from_slice(&data).unwrap())
}

pub fn range(start: u32, end: u32) -> Value {
    json!({"start":{"line":0,"character":start},"end":{"line":0,"character":end}})
}

pub fn init(root: &Path) -> Value {
    let uri = file_uri(root);
    json!({"rootUri":uri,"workspaceFolders":[{"name":"project","uri":uri}],"capabilities":{}})
}

pub struct Client<const MCP: bool>(pub Child, Receiver<Value>);
pub type Agent = Client<true>;
pub type Editor = Client<false>;

impl<const MCP: bool> Client<MCP> {
    pub fn spawn(cmd: &mut Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let msg = if MCP {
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
    #[track_caller]
    pub fn recv(&self) -> Value {
        self.1
            .recv_timeout(Duration::from_secs(18))
            .expect("client stalled or exited")
    }
    pub fn send(&mut self, mut msg: Value) {
        let out = self.0.stdin.as_mut().unwrap();
        if MCP {
            msg["jsonrpc"] = json!("2.0");
            writeln!(out, "{msg}").unwrap();
        } else {
            write_lsp_frame(out, msg).unwrap()
        }
    }
    pub fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"method":method,"params":params}))
    }
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"id":"same","method":method,"params":params}));
        let msg = self.recv();
        assert_eq!(msg["id"], "same", "{msg}");
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }
}
impl<const MCP: bool> Drop for Client<MCP> {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = self.0.kill();
        }
        if let Some(mut out) = self.0.stdin.take()
            && !MCP
        {
            let _ = write_lsp_frame(&mut out, json!({"method":"exit"}));
        }
        let _ = self.0.wait();
    }
}

impl Agent {
    pub fn new(root: &Path) -> Self {
        Self::spawn(&mut command(root))
    }
    pub fn begin(&mut self, name: &str, args: Value) {
        self.send(json!({"id":1,"method":"tools/call","params":{"name":name,"arguments":args}}));
    }
    #[track_caller]
    pub fn finish(&self, fail: bool) -> Value {
        let msg = self.recv();
        assert_eq!(msg["id"], 1, "{msg}");
        let result = &msg["result"];
        assert_eq!(result["isError"], fail, "{msg}");
        let text = result["content"][0]["text"].as_str().unwrap();
        if fail {
            json!(text)
        } else {
            serde_json::from_str(text).unwrap()
        }
    }
    #[track_caller]
    pub fn tool(&mut self, name: &str, args: Value) -> Value {
        self.begin(name, args);
        self.finish(false)
    }
    #[track_caller]
    pub fn error(&mut self, name: &str, args: Value, expected: &str) {
        self.begin(name, args);
        let err = self.finish(true);
        assert!(err.as_str().unwrap().contains(expected), "{name}: {err}")
    }
    pub fn status(&mut self) -> Value {
        self.tool("status", json!({"path":"."}))
    }
    pub fn read(&mut self, path: &str) -> Value {
        self.tool("read_symbol", json!({"path":path,"name":"Outer/f"}))["source"].clone()
    }
}
impl Editor {
    pub fn start(cmd: &mut Command, params: Value) -> (Self, Value) {
        let mut e = Self::spawn(cmd);
        let result = e.request("initialize", params);
        e.notify("initialized", json!({}));
        (e, result)
    }
    pub fn new(root: &Path, params: Value) -> Self {
        Self::start(command(root).args(["lsp", "--"]).arg(driver()), params).0
    }
    pub fn open(&mut self, uri: &str, version: u32, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument":{"uri":uri,"languageId":"rust","version":version,"text":text}}),
        )
    }
    pub fn change(&mut self, uri: &str, version: u32, change: Value) {
        self.notify(
            "textDocument/didChange",
            json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[change]}),
        )
    }
    pub fn status(&mut self) -> Value {
        self.request("test/status", json!({}))
    }
}

fn send(msg: Value) {
    write_lsp_frame(&mut io::stdout().lock(), msg).unwrap()
}
pub fn server() {
    let args: Vec<_> = env::args().skip(1).collect();
    let tag = match args.as_slice() {
        [flag, name] if flag == "--tag" => name.as_str(),
        _ => "test",
    };
    match args.first().map(String::as_str) {
        Some("check") => return println!("checked:{}", io::read_to_string(io::stdin()).unwrap()),
        Some("exit-code") => std::process::exit(args[1].parse().unwrap()),
        Some("--version" | "--help" | "--print-config-schema" | "--socket=9999" | "--") => {
            return println!("passthrough:{}", args[0]);
        }
        _ if env::var_os("PRINT_ONLY").is_some() => return println!("forced"),
        _ => (),
    }
    let exists = |path: &str| Path::new(path).exists();
    let pid = std::process::id();
    let indexing = exists("indexing");
    let pull = tag != "test" || exists("pull");
    let diagnostics = json!([{"message":tag,"range":if tag=="utf8"{range(5,7)}else{range(3,4)}}]);
    let findings = |doc: &Value, docs: &HashMap<String, Value>| {
        let text = doc["text"].as_str().unwrap();
        let mut rows = vec![json!({"message":"existing", "severity":2, "range":range(0,1)})];
        let changed = || {
            docs.iter()
                .find(|(uri, _)| uri.ends_with("/lib.rs"))
                .and_then(|(_, doc)| doc["text"].as_str())
                .map_or_else(
                    || fs::read_to_string("lib.rs").is_ok_and(|s| s.contains("x: i32")),
                    |s| s.contains("x: i32"),
                )
        };
        if text.contains("fn g(") || text.contains("bad") || (text.contains("f();") && changed()) {
            rows.push(json!({"message":"missing value", "severity":1, "range":range(3,4)}));
        }
        json!(rows)
    };
    let publish = |d: &Value, docs: &HashMap<String, Value>| {
        send(json!({"method":"textDocument/publishDiagnostics","params":{
            "uri":d["uri"],"version":d["version"],"diagnostics":findings(d, docs)}}));
    };
    let mut docs = HashMap::<String, Value>::new();
    let mut current = String::new();
    let mut init = Value::Null;
    let mut waiting = Value::Null;
    let mut input = io::stdin().lock();
    while let Some(msg) = read_lsp_frame(&mut input) {
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        let p = &msg["params"];
        let td = &p["textDocument"];
        let uri = td["uri"].as_str().unwrap_or(&current);
        let doc = docs.get(uri).unwrap_or(&Value::Null);
        let result = match method {
            "initialize" if exists("stall") => {
                let file = fs::File::create("initializing").unwrap();
                file.lock().unwrap();
                fs::write("blocked", "").unwrap();
                fs::File::open("stall").unwrap().lock().unwrap();
                return;
            }
            "initialize" => {
                init = p.clone();
                if let Some(tok) = p.get("workDoneToken").filter(|v| !v.is_null()) {
                    send(
                        json!({"method":"$/progress","params":{"token":tok,"value":{"kind":"begin","title":"starting"}}}),
                    );
                }
                let mut caps = json!({"textDocumentSync":2,"diagnosticProvider":pull,
                    "workspace":{"workspaceFolders":{"supported":true,"changeNotifications":true}}});
                if tag == "utf8" {
                    caps["positionEncoding"] = json!("utf-8")
                }
                let mut res = json!({"capabilities":caps,"pid":pid,"argv":args,"path":env::var("PATH").unwrap(),
                    "upstream":env::var("STRUCTURED_TOOLS_UPSTREAM").unwrap_or_default(),"exe":env::args().next()});
                if indexing {
                    res["serverInfo"] = json!({"name":"rust-analyzer"})
                }
                res
            }
            "initialized" => {
                if indexing {
                    send(
                        json!({"method":"experimental/serverStatus","params":{"quiescent":false}}),
                    );
                    send(
                        json!({"id":"config","method":"workspace/configuration","params":{"items":[{},{}]}}),
                    );
                }
                continue;
            }
            "textDocument/didOpen" | "test/diagnostics" => {
                if method == "textDocument/didOpen" {
                    current = uri.to_owned();
                    assert!(docs.insert(current.clone(), td.clone()).is_none());
                    if pull || !exists("push") {
                        continue;
                    }
                }
                if exists("caller-push") {
                    publish(&docs[td["uri"].as_str().unwrap_or(&current)], &docs);
                    continue;
                }
                let d = &docs[&current];
                if exists("late-clear") {
                    send(
                        json!({"method":"textDocument/publishDiagnostics","params":{"uri":d["uri"],"diagnostics":[]}}),
                    );
                    send(
                        json!({"method":"textDocument/publishDiagnostics","params":{"uri":d["uri"],"version":-1,"diagnostics":[]}}),
                    );
                    publish(d, &docs);
                    continue;
                }
                send(
                    json!({"method":"textDocument/publishDiagnostics","params":{"uri":d["uri"],"version":d["version"],"diagnostics":diagnostics}}),
                );
                continue;
            }
            "textDocument/didClose" => {
                docs.remove(uri).unwrap();
                if docs.len() == 1 {
                    current = docs.keys().next().unwrap().clone();
                }
                continue;
            }
            "textDocument/didChange" => {
                let target = docs.get_mut(uri).unwrap();
                current = uri.to_owned();
                let c = &p["contentChanges"][0];
                target["version"] = td["version"].clone();
                target["text"] = if c["range"].is_null() {
                    c["text"].clone()
                } else if c["range"]["start"]["line"] == 99 {
                    json!("desynced")
                } else {
                    assert_eq!(c["range"], range(3, 4));
                    assert_eq!(target["text"], "fn f() {}");
                    json!(format!("fn {}() {{}}", c["text"].as_str().unwrap()))
                };
                if exists("caller-push") {
                    publish(&docs[&current], &docs);
                }
                continue;
            }
            "workspace/didChangeWatchedFiles" => {
                if exists("record") {
                    fs::write("watched.tmp", p["changes"].to_string()).unwrap();
                    fs::rename("watched.tmp", "watched").unwrap();
                }
                continue;
            }
            "workspace/didChangeWorkspaceFolders" => {
                init["workspaceFolders"] = p["event"]["added"].clone();
                continue;
            }
            "test/status" => {
                json!({"pid":pid,"doc":doc,"count":docs.len(),"folders":init["workspaceFolders"]})
            }
            "test/stderr" => {
                eprintln!("from server");
                continue;
            }
            "test/pair" | "textDocument/hover" if method == "test/pair" || exists("pair") => {
                let reply = json!({"id":id,"result":{"pid":pid,"params":p}});
                if waiting.is_null() {
                    waiting = reply;
                    fs::write("pending", "").unwrap();
                } else {
                    assert_ne!(id, &waiting["id"]);
                    send(reply);
                    send(waiting.take());
                }
                continue;
            }
            "textDocument/hover" if tag != "test" => {
                json!({"contents":tag,"pid":pid,"root":init["rootUri"],
                "options":init["initializationOptions"],"language":doc["languageId"]})
            }
            "textDocument/implementation" => json!({"uri":uri,"range":range(3,4)}),
            "textDocument/references" if !exists("hold") => {
                assert_eq!(p["position"]["character"], 3);
                if exists("require-checked") {
                    assert!(fs::read_to_string("observe").unwrap().contains("fn f()"));
                }
                let mut refs = vec![json!({"uri":uri,"range":range(3,4)})];
                if exists("reference-aliases") {
                    let alias = uri.replace("lib.rs", "l%69b.rs");
                    #[cfg(windows)]
                    let alias = if let Some(path) = alias.strip_prefix("file:///")
                        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                        && let Some(suffix) = path[1..].strip_prefix(':')
                    {
                        format!("file:///{}%3A{}", path[..1].to_ascii_uppercase(), suffix)
                    } else {
                        alias
                    };
                    refs.push(json!({"uri":alias,"range":range(3,4)}));
                    refs.push(json!({"uri":alias,"range":range(7,8)}));
                    refs.push(json!({"uri":uri,"range":range(5,6)}));
                }
                if let Ok(files) = fs::read_to_string("reference-targets") {
                    refs.extend(files.lines().map(|u| json!({"uri":u,"range":range(3,4)})));
                }
                if exists("caller.rs") {
                    for _ in 0..2 {
                        refs.push(
                            json!({"uri":uri.replace("lib.rs","caller.rs"),"range":range(3,4)}),
                        );
                    }
                }
                if exists("inline-use") {
                    refs.push(json!({"uri":uri,"range":range(7,8)}))
                }
                if exists("used") {
                    refs.push(json!({"uri":uri,"range":range(10,11)}))
                }
                json!(refs)
            }
            "test/wait" | "textDocument/hover" | "textDocument/references" => {
                waiting = json!({"id":id,"result":"delayed"});
                fs::write("waiting", "").unwrap();
                if method != "test/wait" {
                    send(json!({"method":"test/lookupStarted"}))
                }
                continue;
            }
            "test/finish" => {
                send(waiting.take());
                continue;
            }
            "$/cancelRequest" => {
                assert_eq!(p["id"], waiting["id"]);
                fs::write("cancelled", "").unwrap();
                send(
                    json!({"id":waiting.take()["id"],"error":{"code":-32800,"message":"cancelled"}}),
                );
                continue;
            }
            "test/ask" | "workspace/executeCommand" => {
                waiting = id.clone();
                let mut ask = if method == "test/ask" {
                    p.clone()
                } else {
                    json!({"method":"workspace/applyEdit","params":{"edit":{"changes":{}}}})
                };
                ask["id"] = json!("reverse");
                send(ask);
                continue;
            }
            "" => {
                if id == "config" {
                    assert_eq!(msg["result"], json!([null, null]));
                    continue;
                }
                assert_eq!(id, "reverse");
                send(json!({"id":waiting.take(),"result":msg["result"]}));
                continue;
            }
            "textDocument/documentSymbol" => {
                if exists("count-outlines") {
                    writeln!(
                        fs::OpenOptions::new()
                            .append(true)
                            .open("count-outlines")
                            .unwrap(),
                        "outline"
                    )
                    .unwrap();
                }
                json!([{"name":"Outer","kind":5,"range":range(0,9),"selectionRange":range(0,2),"children":[
                    {"name":"f","kind":6,"range":range(0,9),"selectionRange":range(3,4)}
                ]}])
            }
            "workspace/symbol" => {
                json!([{"name":format!("Sym_{tag}"),"kind":12,"location":{"uri":uri,"range":range(0,1)}}])
            }
            "textDocument/diagnostic" | "textDocument/codeAction" if tag == "broken" => {
                send(json!({"id":id,"error":{"code":-32603,"message":"broken auxiliary"}}));
                continue;
            }
            "textDocument/diagnostic" if exists("observe") => {
                let mut log = fs::OpenOptions::new().append(true).open("observe").unwrap();
                writeln!(log, "{}", doc["text"]).unwrap();
                if exists("slow-caller") && uri.ends_with("/a.rs") && !exists("cancelled") {
                    waiting = json!({"id":id});
                    continue;
                }
                if (exists("baseline-error") && doc["text"] == "fn f() {}")
                    || (exists("post-error") && doc["text"] != "fn f() {}")
                {
                    send(json!({"id":id,"error":{"code":-32603,"message":"diagnostics failed"}}));
                    continue;
                }
                json!({"kind":"full","items":findings(doc, &docs)})
            }
            "textDocument/diagnostic" => json!({"kind":"full","items":diagnostics}),
            "textDocument/rename" => {
                let edits = json!([{"range":range(3,4),"newText":p["newName"]}]);
                let target = fs::read_to_string("target-uri").ok();
                let edit = if let Ok(files) = fs::read_to_string("rename-targets") {
                    let mut changes = json!({});
                    for file in files.lines() {
                        changes[file] = edits.clone();
                    }
                    json!({"changes":changes})
                } else if exists("changes") {
                    json!({"changes":{(target.unwrap()):edits}})
                } else {
                    let version = if exists("version-zero") {
                        Some(json!(0))
                    } else {
                        target.is_none().then(|| doc["version"].clone())
                    };
                    json!({"documentChanges":[{"textDocument":{"uri":target.as_deref().unwrap_or(uri),"version":version},"edits":edits}]})
                };
                if p["newName"] == "delayed" {
                    waiting = json!({"id":id,"result":edit});
                    send(json!({"method":"test/lookupStarted"}));
                    continue;
                }
                edit
            }
            "textDocument/codeAction" if p["context"]["only"] == json!(["refactor.extract"]) => {
                let mut action =
                    json!({"title":"Extract function","kind":"refactor.extract.function"});
                if exists("command-only") {
                    action["command"] = json!({"title":"Run", "command":"run"});
                } else {
                    let edits = json!([{"range":range(0,9),"newText":"fn f() { g() }\nfn g() {}"}]);
                    action["edit"] = json!({"changes":{(uri):edits}});
                    if let Ok(other) = fs::read_to_string("target-uri") {
                        action["edit"]["changes"][other] = edits;
                    }
                }
                json!([action])
            }
            "textDocument/codeAction" => {
                if let Ok(other) = fs::read_to_string("target-uri") {
                    let edits = json!([{"range":range(0,1),"newText":"x"}]);
                    json!([{"title":"peer","edit":{"changes":{other:edits}}},{"title":"self","edit":{"changes":{(uri):edits}}}])
                } else {
                    json!([{"title":tag,"range":p["range"],"diags":p["context"]["diagnostics"]}])
                }
            }
            "textDocument/prepareCallHierarchy" | "textDocument/prepareTypeHierarchy" => {
                json!([{"name":"f","data":"opaque"}])
            }
            "callHierarchy/incomingCalls" => {
                assert_eq!(p["item"]["data"], "opaque");
                json!([{"from":{"uri":uri,"name":"caller"},"fromRanges":[range(3,4),range(7,8)]}])
            }
            "typeHierarchy/supertypes"
            | "typeHierarchy/subtypes"
            | "callHierarchy/outgoingCalls" => {
                assert_eq!(p["item"]["data"], "opaque");
                json!([method])
            }
            "textDocument/typeDefinition"
            | "textDocument/signatureHelp"
            | "textDocument/documentHighlight" => {
                assert_eq!(p["position"]["character"], 3);
                json!(method)
            }
            "textDocument/definition" => return,
            "shutdown" => {
                fs::write("shutdown", "").unwrap();
                Value::Null
            }
            "exit" => {
                fs::write("exited", "").unwrap();
                return;
            }
            _ => panic!("unexpected {msg}"),
        };
        send(json!({"id":id,"result":result}));
    }
}
