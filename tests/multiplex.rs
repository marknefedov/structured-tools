//! Run actual stdio clients against a deterministic, deliberately out-of-order LSP.
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

fn send(mut message: Value) {
    message["jsonrpc"] = json!("2.0");
    let body = message.to_string();
    let mut out = io::stdout().lock();
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    out.flush().unwrap();
}

fn fake_server() {
    let mut input = io::stdin().lock();
    let mut first: Option<Value> = None;
    let mut document = Value::Null;
    let mut ready = false;
    loop {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        let size = line
            .trim()
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        line.clear();
        input.read_line(&mut line).unwrap();
        assert_eq!(line, "\r\n");
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes).unwrap();
        let msg: Value = serde_json::from_slice(&bytes).unwrap();
        let id = &msg["id"];
        match msg["method"].as_str().unwrap_or_default() {
            "initialize" if Path::new("stall").exists() => {
                let file = fs::File::create("initializing").unwrap();
                file.lock().unwrap();
                fs::write("blocked", "").unwrap();
                thread::sleep(Duration::from_secs(30));
                return;
            }
            "initialize" => send(
                json!({"id":id,"result":{"serverInfo":{"name":"rust-analyzer"},"capabilities":{}}}),
            ),
            "initialized" => {
                send(json!({"method":"experimental/serverStatus","params":{"quiescent":false}}));
                send(json!({"id":1,"method":"workspace/configuration","params":{"items":[{},{}]}}));
            }
            "" => {
                assert_eq!(msg["result"], json!([null, null]));
                ready = true;
                send(json!({"method":"experimental/serverStatus","params":{"quiescent":true}}));
            }
            "textDocument/didOpen" => {
                assert!(ready && document.is_null());
                document = msg["params"]["textDocument"].clone();
            }
            "textDocument/didClose" => {
                assert!(!document.is_null());
                document = Value::Null;
            }
            "textDocument/hover" => {
                // Sending two requests with the same MCP ID must yield distinct LSP IDs.
                let reply = json!({"id":id,"result":{"line":msg["params"]["position"]["line"],"pid":std::process::id()}});
                if let Some(previous) = first.take() {
                    assert_ne!(previous["id"], *id);
                    send(reply);
                    send(previous);
                } else {
                    first = Some(reply);
                }
            }
            "textDocument/documentSymbol" => send(json!({"id":id,"result":document})),
            "textDocument/references" => {
                fs::write("waiting", id.to_string()).unwrap();
            }
            "$/cancelRequest" => {
                let waiting = fs::read_to_string("waiting").unwrap();
                assert_eq!(msg["params"]["id"].to_string(), waiting);
                fs::write("cancelled", "ok").unwrap();
                send(
                    json!({"id":msg["params"]["id"],"error":{"code":-32800,"message":"cancelled"}}),
                );
            }
            "textDocument/definition" => return, // Simulate a crash.
            "shutdown" => {
                fs::write("shutting-down", "").unwrap();
                thread::sleep(Duration::from_millis(450));
                send(json!({"id":id,"result":null}));
            }
            "exit" => {
                fs::write("exited", "ok").unwrap();
                return;
            }
            _ => panic!("unexpected {msg}"),
        }
    }
}

struct Agent(Child, BufReader<ChildStdout>);
impl Agent {
    fn command(root: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_structured-tools"));
        cmd.args(["--root"])
            .arg(root)
            .env(
                if cfg!(windows) { "USERPROFILE" } else { "HOME" },
                root.parent().unwrap(),
            )
            .env(
                "STRUCTURED_TOOLS_RUST_ANALYZER",
                env::current_exe().unwrap(),
            )
            .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "2")
            .env("TEST_FAKE_LSP", "1");
        cmd
    }

    fn new(root: &Path) -> Self {
        let mut child = Self::command(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut agent = Self(child, out);
        agent.send("initialize", json!({"protocolVersion":"2025-06-18"}));
        assert_eq!(agent.read()["protocolVersion"], "2025-06-18");
        writeln!(
            agent.0.stdin.as_mut().unwrap(),
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        agent.send("tools/list", json!({}));
        assert!(
            agent.read()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "hover")
        );
        agent
    }
    fn send(&mut self, method: &str, params: Value) {
        let req = json!({"jsonrpc":"2.0","id":7,"method":method,"params":params});
        writeln!(self.0.stdin.as_mut().unwrap(), "{req}").unwrap();
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.1.read_line(&mut line).unwrap();
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], 7);
        msg["result"].clone()
    }
    fn call(&mut self, name: &str, args: Value) {
        self.send("tools/call", json!({"name":name,"arguments":args}));
    }
    fn result(&mut self) -> Value {
        let reply = self.read();
        assert_eq!(reply["isError"], false, "{reply}");
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.0.stdin.take();
        self.0.wait().unwrap();
    }
}

fn main() {
    if env::var_os("TEST_FAKE_LSP").is_some() {
        return fake_server();
    }
    let root = env::temp_dir().join(format!("structured tools test {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(root.join("outside.rs"), "secret").unwrap();
    let file = project.join("lib.rs");
    fs::write(&file, "// α\n// β\n").unwrap();
    fs::create_dir(project.join("sub")).unwrap();
    fs::write(project.join("sub/mod.rs"), "// nested").unwrap();

    let mut a = Agent::new(&project);
    let mut b = Agent::new(&project.join("."));
    let position = |line: u32| json!({"path":"lib.rs","line":line,"character":0});
    a.call("hover", position(0));
    b.call("hover", position(1));
    let (left, right) = (a.result(), b.result());
    assert_eq!(left["line"], 0);
    assert_eq!(right["line"], 1);
    assert_eq!(left["pid"], right["pid"]);
    a.call("status", json!({}));
    b.call("status", json!({}));
    let status = a.result();
    assert_eq!(status, b.result());
    assert_eq!(status["servers"]["rust-analyzer"], left["pid"]);
    a.call("references", position(0));
    wait_for(|| project.join("waiting").exists());
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["text"], "// α\n// β\n");
    fs::write(&file, "// edited during lookup").unwrap();
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.read()["isError"], true);
    assert!(
        a.read()["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["text"], "// edited during lookup");
    assert!(project.join("cancelled").exists());
    b.call("status", json!({}));
    assert_eq!(status, b.result());
    drop(a);

    let other = root.join("worktree");
    fs::create_dir(&other).unwrap();
    let mut c = Agent::new(&other);
    c.call("status", json!({}));
    let isolated = c.result();
    assert_ne!(isolated["broker_pid"], status["broker_pid"]);
    assert_eq!(isolated["servers"], json!({}));
    drop(c);

    b.call("symbols", json!({"path":"../outside.rs"}));
    let failure = b.read();
    assert_eq!(failure["isError"], true);
    assert!(
        failure["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("inside the project")
    );
    for path in ["sub/mod.rs", "./sub/mod.rs", "sub/../sub/mod.rs"] {
        b.call("symbols", json!({"path":path}));
        assert_eq!(b.result()["text"], "// nested");
    }
    fs::write(&file, "// changed 🦀").unwrap();
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["text"], "// changed 🦀");
    b.call("definition", position(0));
    assert_eq!(b.read()["isError"], true);
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["languageId"], "rust");
    b.call("status", json!({}));
    assert_ne!(b.result()["servers"], status["servers"]);
    // A client which has only initialized must also keep the LSP alive.
    let mut last = Agent::new(&project);
    drop(b);
    last.call("status", json!({}));
    assert_eq!(last.result()["broker_pid"], status["broker_pid"]);
    drop(last);
    wait_for(|| project.join("shutting-down").exists());
    // Arrive after listener teardown but while the previous LSP is draining.
    let mut b = Agent::new(&project);
    b.call("status", json!({}));
    let replacement = b.result();
    assert_ne!(replacement["broker_pid"], status["broker_pid"]);
    assert_eq!(replacement["servers"], json!({}));
    wait_for(|| project.join("exited").exists());
    let state = root.join(".structured-tools");
    let empty = || fs::read_dir(&state).unwrap().next().is_none();
    drop(b);
    wait_for(empty);

    // Kill the last client in the middle of an outstanding LSP request.
    fs::remove_file(project.join("exited")).unwrap();
    fs::remove_file(project.join("waiting")).unwrap();
    let mut b = Agent::new(&project);
    b.call("references", position(0));
    wait_for(|| project.join("waiting").exists());
    b.0.kill().unwrap();
    drop(b);
    wait_for(|| project.join("exited").exists() && empty());

    // Keep the client alive across a real broker crash.
    let mut broker = Agent::command(&project).arg("--broker").spawn().unwrap();
    let address = || {
        fs::read_dir(&state)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "addr"))
    };
    wait_for(|| address().is_some());
    let address = address().unwrap();
    let mut client = Agent::new(&project);
    client.call("status", json!({}));
    assert_eq!(client.result()["broker_pid"], broker.id());
    broker.kill().unwrap();
    broker.wait().unwrap();
    assert!(address.exists());

    // Simulate files left by a dead broker, even for an unrelated project.
    for ext in ["addr", "tmp", "lock"] {
        fs::write(state.join(format!("0123456789abcdef.{ext}")), "obsolete").unwrap();
    }
    // Another project's cleanup can hold this lock while the stale
    // address still exists. Keep it through several startup attempts.
    let lock = fs::File::options()
        .write(true)
        .open(address.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    fs::write(&address, "stale").unwrap();
    client.call("symbols", json!({"path":"lib.rs"}));
    thread::sleep(Duration::from_millis(350));
    fs::remove_file(address).unwrap();
    drop(lock);
    assert_eq!(client.result()["languageId"], "rust");
    client.call("status", json!({}));
    assert_ne!(client.result()["broker_pid"], broker.id());
    assert!(!state.join("0123456789abcdef.lock").exists());
    drop(client);
    wait_for(empty);
    // A server stuck in initialize must not hold up the last disconnect.
    fs::write(project.join("stall"), "").unwrap();
    let mut client = Agent::new(&project);
    client.call("symbols", json!({"path":"lib.rs"}));
    wait_for(|| project.join("blocked").exists());
    client.0.kill().unwrap();
    drop(client);
    wait_for(empty);
    fs::File::open(project.join("initializing"))
        .unwrap()
        .try_lock()
        .unwrap();
    wait_for(|| fs::remove_dir_all(&root).is_ok());
    println!(
        "passed routing, timeout isolation, disk refresh, crash recovery and last-client shutdown"
    );
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for broker lifecycle event"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
