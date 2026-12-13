//! Run actual stdio clients against a deterministic, deliberately out-of-order LSP.
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
                // Ignore stdin EOF. Only killing this process can release
                // "initializing" while the test holds the stall lock.
                fs::File::open("stall").unwrap().lock().unwrap();
                return;
            }
            "initialize" => {
                // Queue the busy signal before the initialize reply, so the
                // test never races the optional server-status grace period.
                send(json!({"method":"experimental/serverStatus","params":{"quiescent":false}}));
                send(
                    json!({"id":id,"result":{"serverInfo":{"name":"rust-analyzer"},"capabilities":{}}}),
                );
            }
            "initialized" => {
                // Leave the initialization grace period while still indexing.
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
                assert!(first.is_none(), "closed while hover was pending");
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
                    fs::write("hover-pending", "").unwrap();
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
                if cfg!(windows) { "TMP" } else { "TMPDIR" },
                root.parent().unwrap(),
            )
            .env(
                if cfg!(windows) { "USERPROFILE" } else { "HOME" },
                root.parent().unwrap().join("home"),
            )
            .env(
                "STRUCTURED_TOOLS_RUST_ANALYZER",
                env::current_exe().unwrap(),
            )
            .env("STRUCTURED_TOOLS_TIMEOUT_SECS", "40");
        cmd
    }

    fn new(root: &Path) -> Self {
        Self::spawn(&mut Self::command(root)).initialize()
    }

    fn spawn(cmd: &mut Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Self(child, out)
    }

    fn initialize(mut self) -> Self {
        self.send("initialize", json!({"protocolVersion":"2025-06-18"}));
        assert_eq!(self.read()["protocolVersion"], "2025-06-18");
        writeln!(
            self.0.stdin.as_mut().unwrap(),
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        self.send("tools/list", json!({}));
        assert!(
            self.read()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "hover")
        );
        self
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

    fn expect_error(&mut self, message: &str) {
        let reply = self.read();
        assert_eq!(reply["isError"], true, "{reply}");
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(message),
            "{reply}"
        );
    }

    fn status(&mut self) -> Value {
        self.call("status", json!({}));
        self.result()
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = self.0.kill();
        }
        self.0.stdin.take();
        let _ = self.0.wait();
    }
}

fn main() {
    if env::var_os("STRUCTURED_TOOLS_RUST_ANALYZER")
        == Some(env::current_exe().unwrap().into_os_string())
    {
        return fake_server();
    }
    scenario("multiplexing, disk edits and last-client shutdown", sharing);
    scenario("request timeout isolation", cancellation);
    scenario("last client killed mid-request", disconnect);
    scenario("broker crash and stale state", recovery);
    scenario("startup while the project lock is held", contention);
    scenario("last client killed during initialization", initializing);
}

const ORIGINAL: &str = "// α\n// β\n";

fn position(line: u32) -> Value {
    json!({"path":"lib.rs","line":line,"character":0})
}

fn scenario(name: &str, run: fn(&Path, &Path)) {
    println!("testing {name}");
    let root = env::temp_dir().join(format!(
        "structured tools test {:x}-{:x}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("lib.rs"), ORIGINAL).unwrap();
    #[cfg(unix)]
    let state = root.join(format!("structured-tools-{}", unsafe { libc::geteuid() }));
    #[cfg(not(unix))]
    let state = root.join("structured-tools");
    run(&project, &state);
    wait_empty(&state);
    assert!(
        fs::read_dir(home).unwrap().next().is_none(),
        "broker wrote to the home directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(state.symlink_metadata().unwrap().mode() & 0o777, 0o700);
    }
    wait_for(|| fs::remove_dir_all(&root).is_ok());
}

fn sharing(project: &Path, _: &Path) {
    let root = project.parent().unwrap();
    fs::write(root.join("outside.rs"), "secret").unwrap();
    let file = project.join("lib.rs");
    fs::create_dir(project.join("sub")).unwrap();
    fs::write(project.join("sub/mod.rs"), "// nested").unwrap();

    // Both clients start before either handshake is awaited.
    let a = Agent::spawn(&mut Agent::command(project));
    let b = Agent::spawn(&mut Agent::command(&project.join(".")));
    let (mut a, mut b) = (a.initialize(), b.initialize());
    assert_eq!(a.status()["servers"], json!({}));

    // The first hover stays pending until the second hover releases it.
    a.call("hover", position(0));
    wait_for(|| project.join("hover-pending").exists());
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["text"], ORIGINAL);
    fs::write(&file, "// edited during lookup").unwrap();
    b.call("symbols", json!({"path":"lib.rs"}));
    b.expect_error("file changed during another query");
    fs::write(&file, ORIGINAL).unwrap();
    b.call("hover", position(1));
    let (left, right) = (a.result(), b.result());
    assert_eq!(left["line"], 0);
    assert_eq!(right["line"], 1);
    assert_eq!(left["pid"], right["pid"]);
    let status = a.status();
    assert_eq!(status, b.status());
    assert_eq!(status["servers"]["rust-analyzer"], left["pid"]);
    drop(a);

    let other = root.join("worktree");
    fs::create_dir(&other).unwrap();
    let mut c = Agent::new(&other);
    let isolated = c.status();
    assert_ne!(isolated["broker_pid"], status["broker_pid"]);
    assert_eq!(isolated["servers"], json!({}));
    drop(c);
    assert_eq!(status, b.status());

    b.call("symbols", json!({"path":"../outside.rs"}));
    b.expect_error("inside the project");
    for path in ["sub/mod.rs", "./sub/mod.rs", "sub/../sub/mod.rs"] {
        b.call("symbols", json!({"path":path}));
        assert_eq!(b.result()["text"], "// nested");
    }
    fs::write(&file, "// changed 🦀").unwrap();
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["text"], "// changed 🦀");
    b.call("definition", position(0));
    b.expect_error("closed stdout");
    assert_eq!(b.status()["servers"], json!({}));
    b.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(b.result()["languageId"], "rust");
    let restarted = b.status();
    assert!(restarted["servers"]["rust-analyzer"].is_number());
    // A client which has only initialized must also keep the LSP alive.
    let mut last = Agent::new(project);
    drop(b);
    assert_eq!(last.status(), restarted);
    drop(last);
    wait_for(|| project.join("shutting-down").exists());
    // Reconnect as soon as shutdown begins, including when draining already finished.
    let mut b = Agent::new(project);
    let replacement = b.status();
    assert_eq!(replacement["servers"], json!({}));
    wait_for(|| project.join("exited").exists());
}

fn cancellation(project: &Path, _: &Path) {
    // The server intentionally withholds the reply until it sees cancellation.
    let mut slow = Agent::spawn(Agent::command(project).env("STRUCTURED_TOOLS_TIMEOUT_SECS", "1"))
        .initialize();
    let mut peer = Agent::new(project);
    slow.call("references", position(0));
    slow.expect_error("language server request timed out");
    wait_for(|| project.join("cancelled").exists());
    let before = peer.status();
    assert!(before["servers"]["rust-analyzer"].is_number());
    peer.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(peer.result()["text"], ORIGINAL);
    assert_eq!(peer.status(), before);
}

fn disconnect(project: &Path, _: &Path) {
    let mut b = Agent::new(project);
    b.call("references", position(0));
    wait_for(|| project.join("waiting").exists());
    b.0.kill().unwrap();
    drop(b);
    wait_for(|| project.join("exited").exists());
    assert!(
        !project.join("cancelled").exists(),
        "request timed out before disconnect"
    );
}

fn endpoint(state: &Path) -> std::path::PathBuf {
    // A standalone broker creates its private state directory during startup.
    wait_for(|| state.is_dir());
    let address = || {
        fs::read_dir(state)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "addr"))
    };
    wait_for(|| address().is_some());
    address().unwrap()
}

fn recovery(project: &Path, state: &Path) {
    // Keep the client alive across a real broker crash.
    let mut broker = Agent::command(project).arg("--broker").spawn().unwrap();
    let address = endpoint(state);
    let mut client = Agent::new(project);
    assert_eq!(client.status()["broker_pid"], broker.id());
    broker.kill().unwrap();
    broker.wait().unwrap();
    let dead_endpoint = fs::read(&address).unwrap();

    // Simulate files left by a dead broker, even for an unrelated project.
    for ext in ["addr", "tmp", "lock"] {
        fs::write(state.join(format!("0123456789abcdef.{ext}")), "obsolete").unwrap();
    }
    client.call("symbols", json!({"path":"lib.rs"}));
    assert_eq!(client.result()["languageId"], "rust");
    assert_ne!(fs::read(address).unwrap(), dead_endpoint);
    for ext in ["addr", "tmp", "lock"] {
        assert!(!state.join(format!("0123456789abcdef.{ext}")).exists());
    }
}

fn contention(project: &Path, state: &Path) {
    let client = Agent::new(project);
    let address = endpoint(state);
    drop(client);
    wait_empty(state);

    // Simulate another process sweeping this stale endpoint. A competing
    // broker must exit without replacing the address or stealing the lease.
    let lock = fs::File::create(address.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    fs::write(&address, "stale").unwrap();
    assert!(
        Agent::command(project)
            .arg("--broker")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read(&address).unwrap(), b"stale");

    // Point the stale record at a listener that never authenticates. Observe
    // the initial connection, the probe after spawning, and a retry. Each
    // accept proves the client has already finished reading the address.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut record = [0; 34];
    record[..2].copy_from_slice(&listener.local_addr().unwrap().port().to_be_bytes());
    fs::write(&address, record).unwrap();
    let client = Agent::spawn(&mut Agent::command(project));
    for _ in 0..2 {
        wait_for(|| listener.accept().is_ok());
    }
    let mut probe = None;
    wait_for(|| {
        probe = listener.accept().ok();
        probe.is_some()
    });
    fs::remove_file(address).unwrap();
    drop(lock);
    drop(probe);
    assert_eq!(client.initialize().status()["servers"], json!({}));
}

fn initializing(project: &Path, state: &Path) {
    let stall = fs::File::create(project.join("stall")).unwrap();
    stall.lock().unwrap();
    let mut client = Agent::new(project);
    client.call("symbols", json!({"path":"lib.rs"}));
    wait_for(|| project.join("blocked").exists());
    client.0.kill().unwrap();
    drop(client);
    wait_empty(state);
    fs::File::open(project.join("initializing"))
        .unwrap()
        .try_lock()
        .unwrap();
}

#[track_caller]
fn wait_empty(state: &Path) {
    wait_for(|| fs::read_dir(state).unwrap().next().is_none());
}

#[track_caller]
fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for broker lifecycle event"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
