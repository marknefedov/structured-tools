#![forbid(unsafe_code)]
mod check;
mod common;
mod feedback_review;
use check::{check_files, check_push, check_uses};
use common::*;
use feedback_review::{caller_aliases, caller_delayed, caller_partial, caller_push};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const BODY: &str = "fn f() {}";
const LIB: &str = "lib.rs";
const RA: &str = "rust-analyzer";

fn main() {
    if env::var_os("SCRIPT_SERVER").is_some() {
        return server();
    }
    let started = Instant::now();
    macro_rules! scenarios {
        ($($run:ident),*) => { [ $((stringify!($run), $run as fn(&Path))),* ] };
    }
    let cases = scenarios! {
        indexing, timeout, shims, passthrough, launchers, polyglot, projects,
        mixed, editors, proxy, tools, sharing, snapshot, safety, revisions,
        trust, discovery, adopt, warnings, recovery, contention, initializing,
        disconnect, agent_first, custom, agent_catalog, keep_warm, review, go_versions, batches, extraction, inspect,
        feedback, feedback_push, feedback_editor, feedback_rename, check_files, check_push, check_uses, impact, read_batch, local_commands, rename_cli, reference_aliases, reference_batch,
        caller_aliases, caller_partial, caller_push, caller_delayed
    };
    let total = cases.len();
    let queue = std::sync::Mutex::new(cases.into_iter());
    let failures = std::sync::Mutex::new(vec![]);
    thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let Some((name, run)) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let result = std::panic::catch_unwind(|| {
                        let tmp = TempDir::new(name);
                        let root = tmp.0.join("project");
                        fs::create_dir_all(root.join(".git")).unwrap();
                        write(&root, LIB, BODY);
                        run(&root);
                        if state(&root).exists() {
                            empty(&root)
                        }
                    });
                    if result.is_err() {
                        failures.lock().unwrap().push(name)
                    }
                }
            });
        }
    });
    let failed = failures.into_inner().unwrap();
    println!(
        "{total} scenarios, {} failed in {:.2?}",
        failed.len(),
        started.elapsed()
    );
    assert!(failed.is_empty(), "failed: {failed:?}");
}

fn write(root: &Path, path: &str, data: impl AsRef<[u8]>) {
    fs::write(root.join(path), data).unwrap()
}
fn base(root: &Path) -> &Path {
    root.parent().unwrap()
}
fn uri(root: &Path) -> String {
    file_uri(&root.join(LIB))
}
fn pos(path: impl AsRef<Path>) -> Value {
    json!({"path":path.as_ref(),"line":0,"character":3})
}
fn rename() -> Value {
    json!({"path":LIB,"name":"f","new_name":"g"})
}
fn wait(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(12), "event timed out");
        thread::sleep(Duration::from_millis(10))
    }
}
fn editor(root: &Path) -> Editor {
    let mut e = Editor::new(root, init(root));
    e.open(&uri(root), 1, BODY);
    e.status();
    e
}
fn editors(root: &Path) {
    let uri = uri(root);
    let folders =
        json!([{"name":"first","uri":file_uri(root)},{"name":"second","uri":file_uri(base(root))}]);
    let open = |version| {
        let mut e = Editor::new(
            root,
            json!({"processId":version,"capabilities":{},"workspaceFolders":folders}),
        );
        e.open(&uri, version, BODY);
        e
    };
    let mut a = open(1);
    let pid = a.status()["pid"].clone();
    let mut b = open(12);
    assert_eq!(b.status()["pid"], pid);
    assert_eq!(b.status()["doc"]["version"], 1);
    a.notify("test/diagnostics", json!({}));
    assert_eq!(a.recv()["params"]["version"], 1);
    assert_eq!(b.recv()["params"]["version"], 12);
    a.send(json!({"id":7,"method":"test/pair","params":"a"}));
    a.status();
    b.send(json!({"id":7,"method":"test/pair","params":"b"}));
    assert_eq!(a.recv()["result"]["params"], "a");
    assert_eq!(b.recv()["result"]["params"], "b");
    a.send(json!({"id":"C","method":"test/wait"}));
    a.notify("$/cancelRequest", json!({"id":"C"}));
    let err = a.recv();
    assert_eq!(err["id"], "C");
    assert_eq!(err["error"]["code"], -32800);
    b.send(json!({"id":42,"method":"workspace/executeCommand","params":{"command":"edit"}}));
    let callback = b.recv();
    assert_eq!(callback["method"], "workspace/applyEdit");
    b.send(json!({"id":callback["id"],"result":{"applied":true}}));
    assert_eq!(b.recv()["result"]["applied"], true);
    let edit =
        json!({"method":"workspace/applyEdit","params":{"edit":{"changes":{(uri.clone()):[]}}}});
    assert_eq!(a.request("test/ask", edit)["applied"], false);
    b.send(json!({"id":"config","method":"test/ask","params":{"method":"workspace/configuration","params":{"items":[{}]}}}));
    let q = a.recv();
    assert_eq!(q["method"], "workspace/configuration");
    b.send(json!({"id":q["id"],"result":["wrong"]}));
    b.status();
    a.send(json!({"id":q["id"],"result":["correct"]}));
    assert_eq!(b.recv()["result"], json!(["correct"]));
    for n in 0..270 {
        b.open(&file_uri(&root.join(format!("{n}.rs"))), 1, BODY);
    }
    b.change(&uri, 13, json!({"range":range(3,4),"text":"edited"}));
    let fork = b.status();
    assert_ne!(fork["pid"], pid);
    assert_eq!(fork["count"], 271);
    assert_eq!(fork["doc"]["text"], "fn edited() {}");
    assert_eq!(a.status()["doc"]["text"], BODY);
    let mut c = open(2);
    assert_eq!(c.recv()["params"]["version"], 2);
    c.notify(
        "workspace/didChangeWorkspaceFolders",
        json!({"event":{"added":[folders[1]],"removed":[folders[0]]}}),
    );
    assert_eq!(c.status()["folders"], json!([folders[1]]));
    assert_eq!(a.status()["folders"], folders);
    for e in [&mut c, &mut b, &mut a] {
        assert_eq!(e.request("shutdown", Value::Null), Value::Null);
    }
}

fn agent_first(root: &Path) {
    adoption(root, false)
}
fn custom(root: &Path) {
    adoption(root, true)
}
fn adoption(root: &Path, custom: bool) {
    let mut m = Agent::new(root);
    assert_eq!(m.read(LIB), BODY);
    let pid = m.status()["servers"][RA].clone();
    let mut opts = init(root);
    if custom {
        opts["initializationOptions"] = json!({"mode":"custom"})
    }
    let mut e = Editor::new(root, opts);
    e.open(&uri(root), 1, "fn x() {}");
    assert_eq!(e.status()["pid"] != pid, custom);
    assert_eq!(m.read(LIB), "fn x() {}")
}

fn mixed(root: &Path) {
    write(root, LIB, "fn d() {}");
    let uri = uri(root).replace(LIB, "l%69b.rs");
    let mut opts = init(root);
    opts["capabilities"] =
        json!({"workspace":{"applyEdit":true,"workspaceEdit":{"documentChanges":true}}});
    let mut e = Editor::new(root, opts.clone());
    e.open(&uri, 7, BODY);
    let pid = e.status()["pid"].clone();
    let mut m = Agent::new(root);
    assert_eq!(m.read(LIB), BODY);
    let st = m.status();
    assert_eq!(st["servers"][RA], pid);
    assert_eq!(st["sessions"][0]["editors"], 1);
    assert!(st.get("warnings").is_none());
    m.error(
        "restart_language_server",
        json!({"path":LIB}),
        "used by an editor",
    );
    e.notify("test/diagnostics", json!({}));
    assert_eq!(e.recv()["params"]["version"], 7);
    let diags = m.tool("diagnostics", json!({"path":LIB}));
    assert_eq!(diags[0]["message"], "test");
    m.begin("hover", pos(LIB));
    assert_eq!(e.recv()["method"], "test/lookupStarted");
    e.change(&uri, 8, json!({"range":range(3,4),"text":"z"}));
    e.notify("test/finish", Value::Null);
    m.finish(true);
    assert_eq!(m.read(LIB), "fn z() {}");
    m.tool("rename_preview", rename());
    for accepted in [false, true] {
        m.begin("rename_symbol", rename());
        let req = e.recv();
        assert_eq!(req["method"], "workspace/applyEdit");
        let delta = &req["params"]["edit"]["documentChanges"][0];
        assert_eq!(delta["textDocument"], json!({"uri":uri,"version":8}));
        assert_eq!(delta["edits"][0]["newText"], "g");
        e.send(json!({"id":req["id"],"result":{"applied":accepted,"failureReason":"rejected"}}));
        m.finish(!accepted);
        assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), "fn d() {}")
    }
    e.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}));
    e.status();
    assert_eq!(m.read(LIB), "fn d() {}");
    e.open(&uri, 9, BODY);
    e.status();
    let mut b = Editor::new(root, opts);
    b.open(&uri, 1, BODY);
    assert_eq!(b.status()["pid"], pid);
    m.error("rename_symbol", rename(), "multiple editors");
    b.change(&uri, 2, json!({"text":"fn x() {}"}));
    assert_ne!(b.status()["pid"], pid);
    m.error(
        "read_symbol",
        json!({"path":LIB,"name":"f"}),
        "conflicting editor sessions",
    );
}

fn proxy(root: &Path) {
    let spawn = || {
        let mut cmd = command(root);
        cmd.args(["lsp", "--"]).arg(driver()).stderr(Stdio::piped());
        let mut e = Editor::spawn(&mut cmd);
        let mut err = BufReader::new(e.0.stderr.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            err.read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        (e, rx)
    };
    let (mut a, err1) = spawn();
    let mut opts = init(root);
    opts["workDoneToken"] = json!("one");
    a.send(json!({"id":1,"method":"initialize","params":opts}));
    let prog = a.recv();
    assert_eq!(prog["method"], "$/progress");
    assert_eq!(prog["params"]["token"], "one");
    assert_eq!(prog["params"]["value"]["kind"], "begin");
    let pid = a.recv()["result"]["pid"].clone();
    a.notify("initialized", json!({}));
    let (mut b, err2) = spawn();
    opts["workDoneToken"] = json!("two");
    assert_eq!(b.request("initialize", opts)["pid"], pid);
    b.notify("initialized", json!({}));
    b.status();
    a.notify("test/stderr", Value::Null);
    for rx in [err1, err2] {
        let line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(line.trim(), "from server")
    }
    drop(b);
    let u = uri(root);
    write(root, "b.rs", BODY);
    a.open(&u, 1, BODY);
    a.open(&file_uri(&root.join("b.rs")), 1, "fn b() {}");
    a.change(&u,2,json!({"range":{"start":{"line":99,"character":0},"end":{"line":99,"character":1}},"text":"x"}));
    assert_eq!(a.status()["doc"]["version"], 2);
    let mut m = Agent::new(root);
    m.error("read_symbol", json!({"path":LIB,"name":"f"}), "out of sync");
    assert_eq!(m.read("b.rs"), "fn b() {}");
    a.change(&u, 3, json!({"text":BODY}));
    assert_eq!(a.status()["doc"]["version"], 3);
    assert_eq!(m.read(LIB), BODY)
}

fn read_batch(root: &Path) {
    let mut m = Agent::new(root);
    let params = json!({"path":LIB,"name":["missing","Outer/f"]});
    let rows = m.tool("read_symbol", params.clone());
    assert!(rows[0]["error"].as_str().unwrap().contains("missing"));
    assert_eq!(rows[1], json!({"source":BODY}));
    let rows = m.tool(
        "read_symbol",
        json!({"path":LIB,"name":["f"],"format":"full"}),
    );
    assert_eq!(rows[0]["name_path"], "Outer/f");
    assert_eq!(rows[0]["source"], BODY);
    for names in [
        json!([]),
        json!(vec!["f"; 17]),
        json!([""]),
        json!(["f", 1]),
        json!(["f", "f"]),
    ] {
        m.error("read_symbol", json!({"path":LIB,"name":names}), "name");
    }
    m.error(
        "read_symbol",
        json!({"path":LIB,"name":["f"],"context":true}),
        "batch",
    );
    m.error(
        "diagnostics",
        json!({"path":LIB,"fresh":1}),
        "boolean fresh",
    );

    let read = |args: &[&str], ok| output(command(root).args(["read", LIB]).args(args), ok);
    assert!(read(&[], true).contains("1-1 Outer/f"));
    let filtered = read(&["--match", "F"], true);
    assert_eq!(filtered.trim(), "1-1 Outer/f");
    assert!(read(&["--match", "missing"], false).contains("no matching"));
    assert!(read(&["--match"], false).contains("usage:"));
    assert!(read(&["Outer/f"], true).contains(BODY));
    let partial = command(root)
        .args(["read", LIB, "missing", "f"])
        .output()
        .unwrap();
    assert!(!partial.status.success());
    assert!(String::from_utf8(partial.stdout).unwrap().contains(BODY));
    assert!(
        String::from_utf8(partial.stderr)
            .unwrap()
            .contains("missing")
    );
}

fn tools(root: &Path) {
    write(root, "push", "");
    let mut m = Agent::new(root);
    let args = json!({"path":LIB,"name":"Outer/f"});
    let full = json!({"path":LIB,"name":"Outer/f","format":"full"});
    let read = m.tool("read_symbol", args.clone());
    assert_eq!(read, json!({"source":BODY}));
    let symbol = m.tool("read_symbol", full.clone());
    assert_eq!(symbol["source"], read["source"]);
    assert_eq!(symbol["name_path"], "Outer/f");
    assert_eq!(symbol["kind"], 6);
    assert_eq!(symbol["selectionRange"]["start"]["character"], 3);
    for name in ["read_symbol", "referencing_symbols"] {
        let mut explicit = args.clone();
        explicit["format"] = json!("compact");
        assert_eq!(m.tool(name, explicit.clone()), m.tool(name, args.clone()));
        for bad in [json!("short"), json!(false), Value::Null] {
            explicit["format"] = bad;
            m.error(name, explicit.clone(), "expected format");
        }
    }
    let query = json!({"path":LIB,"scope":"file","query":"Outer","depth":1,"include_body":true,"kinds":["Class"]});
    let found = m.tool("find_symbol", query);
    assert_eq!(found[0]["children"][0]["name_path"], "Outer/f");
    let diag = json!({"path":LIB});
    assert_eq!(m.tool("diagnostics", diag.clone())[0]["message"], "test");
    write(root, "pull", "");
    m.tool("restart_language_server", diag.clone());
    assert_eq!(m.tool("diagnostics", diag)[0]["message"], "test");
    // The test server ignores includeDeclaration=false, as Jedi can do.
    assert_eq!(m.tool("referencing_symbols", args.clone()), json!([]));
    assert_eq!(m.tool("references", args.clone())[0]["range"], range(3, 4));
    assert_eq!(
        m.tool("implementations", args.clone())["range"],
        range(3, 4)
    );
    for tool in ["references", "implementations"] {
        let mut params = args.clone();
        params["format"] = json!("compact");
        assert_eq!(m.tool(tool, params), json!({"lib.rs":[1]}));
    }
    write(root, "inline-use", "");
    assert_eq!(
        m.tool(
            "references",
            json!({"path":LIB,"name":"f","format":"sites"})
        ),
        json!({"sites":{"lib.rs":[[1,[4,8],BODY]]}})
    );
    assert_eq!(
        m.tool(
            "references",
            json!({"path":LIB,"name":"f","format":"occurrences"})
        ),
        json!({"lib.rs":[1,1]})
    );
    assert_eq!(
        m.tool(
            "references",
            json!({"path":LIB,"name":"f","format":"usage"})
        ),
        json!({"call_like":{},"other":{"lib.rs":[1]}})
    );
    let refs = m.tool("referencing_symbols", full.clone());
    assert_eq!(refs[0]["symbol"]["name"], "f");
    assert_eq!(refs[0]["location"]["uri"], uri(root));
    assert_eq!(refs[0]["location"]["range"], range(7, 8));
    let compact = json!(["lib.rs:1 Outer/f"]);
    assert_eq!(m.tool("referencing_symbols", args.clone()), compact);
    assert_eq!(m.tool("referencing_symbols", pos(LIB)), compact);
    let callers = m.tool("incoming_calls", full.clone());
    assert_eq!(
        m.tool("incoming_calls", args.clone()),
        json!({"lib.rs":[1]})
    );
    assert_eq!(
        callers[0]["incoming"][0]["fromRanges"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut grouped = pos(LIB);
    grouped["format"] = json!("compact");
    assert_eq!(
        m.tool("incoming_calls", grouped.clone()),
        json!({"lib.rs":[1]})
    );
    grouped["format"] = json!("unexpected");
    m.error("incoming_calls", grouped, "expected format");
    let queries = "type_definition signature_help document_highlights code_actions";
    for name in queries.split_whitespace() {
        m.tool(name, args.clone());
    }
    for (name, key) in [
        ("type_hierarchy", "subtypes"),
        ("incoming_calls", "incoming"),
        ("outgoing_calls", "outgoing"),
    ] {
        let target = if name == "incoming_calls" {
            &full
        } else {
            &args
        };
        assert!(m.tool(name, target.clone())[0][key].is_array())
    }
    let body = || fs::read_to_string(root.join(LIB)).unwrap();
    m.tool("rename_preview", rename());
    assert_eq!(body(), BODY);
    m.tool("rename_symbol", rename());
    assert_eq!(body(), "fn g() {}");
    for (name, content, expected) in [
        ("replace_symbol_body", BODY, BODY),
        ("insert_before_symbol", "// hi\n", "// hi\nfn f() {}"),
        ("insert_after_symbol", "\n// end", "fn f() {}\n// end"),
    ] {
        let out = m.tool(name, json!({"path":LIB,"name":"f","content":content}));
        assert_eq!(out["feedback"]["checked"], 1);
        assert_eq!(body(), expected);
        write(root, LIB, BODY);
    }
    write(root, "used", "");
    assert_eq!(
        m.tool("referencing_symbols", args.clone()),
        json!(["lib.rs:1 Outer/f", "lib.rs:1 -"])
    );
    m.error("safe_delete_symbol", args.clone(), "still referenced");
    assert_eq!(body(), BODY);
    fs::remove_file(root.join("used")).unwrap();
    fs::remove_file(root.join("inline-use")).unwrap();
    // The server reports only the declaration, but another file still uses it.
    write(root, "unindexed.rs", "fn h() { f(); }");
    m.error("safe_delete_symbol", args.clone(), "unindexed.rs");
    assert_eq!(body(), BODY);
    write(root, "unindexed.rs", [0xff]);
    m.error("safe_delete_symbol", args.clone(), "partial");
    assert_eq!(body(), BODY);
    fs::remove_file(root.join("unindexed.rs")).unwrap();
    assert_eq!(m.tool("safe_delete_symbol", args)["feedback"]["checked"], 1);
    assert_eq!(body(), "")
}

fn configured(root: &Path, servers: Value) -> Command {
    let cfg = base(root).join("user.json");
    fs::write(&cfg, json!({"servers":servers}).to_string()).unwrap();
    let mut cmd = launch(root, &binary());
    cmd.env("STRUCTURED_TOOLS_CONFIG", cfg);
    cmd
}
fn polyglot(root: &Path) {
    for dir in ["backend", "frontend"] {
        fs::create_dir(root.join(dir)).unwrap()
    }
    let files =
        "backend/Cargo.toml frontend/package.json backend/app.rs frontend/app.ts app.py db.sql";
    for path in files.split_whitespace() {
        write(root, path, BODY)
    }
    write(root, "unicode.txt", "🦀 fn");
    let exe = driver();
    let servers = json!({
        "backend-rs":{"command":[exe,"--tag","backend"],"languages":{"rs":"rust"},"root_markers":["Cargo.toml"],"initialization_options":{"mode":"backend"}},
        "frontend-ts":{"command":[exe,"--tag","frontend"],"languages":{"ts":"typescript"},"root_markers":["package.json"]},
        "db-sql":{"command":[exe,"--tag","sql"],"extensions":["sql"]},
        "py-primary":{"command":[exe,"--tag","pyright"],"languages":{"py":"python"},"priority":100},
        "py-linter":{"command":[exe,"--tag","ruff"],"languages":{"py":"python"},"role":"auxiliary","priority":50},
        "py-broken":{"command":[exe,"--tag","broken"],"languages":{"py":"python"},"role":"auxiliary","priority":40},
        "uni-utf8":{"command":[exe,"--tag","utf8"],"extensions":["txt"],"priority":100},
        "uni-utf16":{"command":[exe,"--tag","utf16"],"extensions":["txt"],"role":"auxiliary","priority":50}
    });
    let mut m = Agent::spawn(&mut configured(root, servers));
    for (path, dir) in [
        ("backend/app.rs", "backend"),
        ("frontend/app.ts", "frontend"),
    ] {
        let h = m.tool("hover", pos(path));
        assert_eq!(h["contents"], dir);
        assert_eq!(h["root"], file_uri(&root.join(dir)));
        if dir == "backend" {
            assert_eq!(h["options"]["mode"], dir)
        }
    }
    assert_eq!(m.tool("hover", pos("db.sql"))["contents"], "sql");
    for (path, names) in [
        ("app.py", ["pyright", "ruff"]),
        ("unicode.txt", ["utf8", "utf16"]),
    ] {
        let diags = m.tool("diagnostics", json!({"path":path}));
        assert_eq!(diags.as_array().unwrap().len(), 2);
        let mut args = pos(path);
        args["diagnostics"] = diags.clone();
        let actions = m.tool("code_actions", args);
        assert_eq!(actions.as_array().unwrap().len(), 2);
        for (i, name) in names.into_iter().enumerate() {
            let a = &actions[i];
            assert_eq!(diags[i]["message"], name);
            assert_eq!(a["title"], name);
            let utf8 = name == "utf8";
            assert_eq!(diags[i]["range"], range(3, if utf8 { 5 } else { 4 }));
            assert_eq!(a["diags"].as_array().unwrap().len(), 1);
            let (start, end) = if utf8 { (5, 7) } else { (3, 4) };
            assert_eq!(a["range"], range(start, start));
            assert_eq!(a["diags"][0]["range"], range(start, end));
        }
    }
    let broken = json!({"path":"app.py","server":"py-broken"});
    m.error("diagnostics", broken, "broken");
    let ws = m.tool("find_symbol", json!({"query":"Sym","kinds":["Function"]}));
    let has = |name: &str| ws.as_array().unwrap().iter().any(|s| s["name"] == name);
    assert!(has("Sym_backend") && has("Sym_pyright") && !has("Sym_ruff") && !has("Sym_utf16"));
    let before = &m.status()["servers"];
    let restart = m.tool("restart_language_server", json!({"server":"py-linter"}));
    let after = &m.status()["servers"];
    assert_eq!(after["py-primary"], before["py-primary"]);
    assert_eq!(after["py-linter"], restart["pid"]);
    assert_ne!(before["py-linter"], restart["pid"])
}

fn projects(root: &Path) {
    let b = base(root).join("repo-b");
    let wt = base(root).join("worktree");
    fs::create_dir_all(b.join(".git")).unwrap();
    fs::create_dir(&wt).unwrap();
    write(&wt, ".git", "gitdir: ../project/.git/worktrees/wt\n");
    for r in [root, &b, &wt] {
        write(r, "lib.alpha", BODY)
    }
    let servers = json!({"alpha":{"command":[driver(),"--tag","alpha"],"extensions":["alpha"]}});
    let neutral = base(root).join("neutral");
    fs::create_dir(&neutral).unwrap();
    let mut m = Agent::spawn(&mut configured(&neutral, servers));
    let caps =
        json!({"protocolVersion":"2025-11-25","capabilities":{"roots":{"listChanged":true}}});
    let reply = m.request("initialize", caps);
    assert_eq!(reply["protocolVersion"], "2025-11-25");
    let roots = |m: &mut Agent, method: &str, items: Value| {
        m.notify(method, json!({}));
        let q = m.recv();
        assert_eq!(q["method"], "roots/list");
        m.send(json!({"id":q["id"],"result":{"roots":items}}));
    };
    let both = json!([{"uri":file_uri(root)},{"uri":file_uri(&b)}]);
    roots(&mut m, "notifications/initialized", both);
    let list = m.request("tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "hover"));
    let st = m.tool("status", json!({}));
    assert_eq!(st["mode"], "global");
    assert_eq!(st["projects"], json!([]));
    assert_eq!(st["client_roots"].as_array().unwrap().len(), 2);
    let a = m.tool("hover", pos(root.join("lib.alpha")));
    let mut args = pos("lib.alpha");
    args["root"] = json!(b);
    let h = m.tool("hover", args);
    let w = m.tool("hover", pos(wt.join("lib.alpha")));
    assert_ne!(a["pid"], h["pid"]);
    assert_ne!(a["pid"], w["pid"]);
    m.error("hover", pos("lib.alpha"), "ambiguous");
    let st = m.tool("status", json!({}));
    assert_eq!(st["projects"].as_array().unwrap().len(), 3);
    let bp = &st["projects"][1]["broker_pid"];
    assert!(st["projects"][0]["idle_secs"].is_number());
    assert_ne!(&st["projects"][0]["broker_pid"], bp);
    assert_eq!(&m.tool("status", json!({"root":b}))["broker_pid"], bp);
    let only_b = json!([{"uri":file_uri(&b)}]);
    roots(&mut m, "notifications/roots/list_changed", only_b);
    assert_eq!(m.tool("hover", pos("lib.alpha"))["pid"], h["pid"])
}

fn trust(root: &Path) {
    let config = r#"{"allow_project_bins":true}"#;
    write(root, ".structured-tools.json", config);
    Agent::new(root).error("hover", pos(LIB), "untrusted project")
}
fn adopt(root: &Path) {
    write(root, "a.custom", BODY);
    write(root, "b.custom", BODY);
    let mut m = Agent::spawn(&mut launch(root, &binary()));
    m.error(
        "read_symbol",
        json!({"path":"a.custom","name":"f"}),
        "no language server",
    );
    let mut cmd = launch(root, &binary());
    cmd.args(["lsp", "--"])
        .arg(driver())
        .args(["--tag", "custom"]);
    let (mut e, info) = Editor::start(&mut cmd, init(root));
    e.notify("textDocument/didOpen",json!({"textDocument":{"uri":file_uri(&root.join("a.custom")),"languageId":"mylang","version":1,"text":"fn x() {}"}}));
    e.status();
    assert_eq!(m.read("a.custom"), "fn x() {}");
    assert_eq!(m.tool("hover", pos("a.custom"))["pid"], info["pid"]);
    assert_eq!(m.tool("hover", pos("b.custom"))["language"], "mylang")
}

fn revisions(root: &Path) {
    let mut e = editor(root);
    let u = file_uri(&root.join("b.rs"));
    e.open(&u, 1, BODY);
    e.status();
    write(root, "hold", "");
    let mut m = Agent::new(root);
    for (name, version, fail) in [("hover", 2, false), ("references", 3, true)] {
        m.begin(name, pos(LIB));
        assert_eq!(e.recv()["method"], "test/lookupStarted");
        e.change(&u, version, json!({"text":format!("fn b{version}() {{}}")}));
        e.notify("test/finish", Value::Null);
        m.finish(fail);
    }
}

fn safety(root: &Path) {
    let mut a = editor(root);
    let other = file_uri(&root.join("b.rs"));
    write(root, "b.rs", BODY);
    let mut b = Editor::new(root, init(root));
    b.open(&other, 1, "fn unsaved() {}");
    assert_eq!(b.status()["pid"], a.status()["pid"]);
    write(root, "target-uri", &other);
    let request = |name: &str| {
        json!({"id":33,"method":"textDocument/rename","params":{
        "textDocument":{"uri":uri(root)},"position":{"line":0,"character":3},"newName":name}})
    };
    for changes in [false, true] {
        if changes {
            write(root, "changes", "")
        }
        a.send(request("g"));
        assert_eq!(a.recv()["error"]["code"], -32801);
    }
    let params =
        json!({"textDocument":{"uri":uri(root)},"range":range(3,3),"context":{"diagnostics":[]}});
    let actions = a.request("textDocument/codeAction", params);
    assert_eq!(actions.as_array().unwrap().len(), 1);
    assert_eq!(actions[0]["title"], "self");
    let close = json!({"textDocument":{"uri":other}});
    b.notify("textDocument/didClose", close);
    b.status();
    // A disk commit must invalidate even an unversioned edit returned to an editor.
    a.send(request("delayed"));
    assert_eq!(a.recv()["method"], "test/lookupStarted");
    let mut m = Agent::new(root);
    let args = json!({"path":"b.rs","name":"f","new_name":"g"});
    m.tool("rename_symbol", args);
    assert_eq!(m.read("b.rs"), "fn g() {}");
    a.notify("test/finish", Value::Null);
    assert_eq!(a.recv()["error"]["code"], -32801);
}

fn snapshot(root: &Path) {
    let mut m = Agent::new(root);
    let mut peer = Agent::new(root);
    write(root, "record", "");
    m.begin("hover", pos(LIB));
    wait(|| root.join("waiting").exists());
    peer.tool("rename_symbol", rename());
    assert!(m.finish(true).as_str().unwrap().contains("changed"));
    assert_eq!(peer.read(LIB), "fn g() {}");
    wait(|| root.join("watched").exists());
    let changes: Value = serde_json::from_slice(&fs::read(root.join("watched")).unwrap()).unwrap();
    assert_eq!(changes, json!([{"uri":uri(root),"type":2}]));
    fs::remove_file(root.join("waiting")).unwrap();
    write(root, "b.rs", BODY);
    write(root, "target-uri", file_uri(&root.join("b.rs")));
    m.begin("hover", pos("b.rs"));
    wait(|| root.join("waiting").exists());
    write(root, "b.rs", "fn modified() {}");
    peer.error("rename_symbol", rename(), "stale temporary snapshot");
    let body = fs::read_to_string(root.join("b.rs")).unwrap();
    assert_eq!(body, "fn modified() {}");
    m.0.kill().unwrap();
}

fn short(root: &Path) -> Agent {
    Agent::spawn(command(root).env("STRUCTURED_TOOLS_TIMEOUT_SECS", "1"))
}
fn indexing(root: &Path) {
    write(root, "indexing", "");
    let mut m = short(root);
    assert_eq!(m.read(LIB), BODY);
    assert_eq!(m.tool("symbols", json!({"path":LIB}))[0]["name"], "Outer");
    let args = json!({"path":LIB,"scope":"file","query":"Outer"});
    assert_eq!(m.tool("find_symbol", args)[0]["name"], "Outer");
    m.error("hover", pos(LIB), "workspace still indexing");
    assert_eq!(m.status()["sessions"][0]["indexing"], true);
}

fn go_versions(root: &Path) {
    for f in ["lib.go", "other.go"] {
        write(root, f, BODY);
    }
    write(root, "version-zero", "");
    write(root, "target-uri", file_uri(&root.join("other.go")));
    let servers = json!({"gopls":{"command":[driver(),"--tag","go"]},"rust-analyzer":{"command":[driver(),"--tag","rust"]}});
    let mut m = Agent::spawn(&mut configured(root, servers));
    let mut a = rename();
    a["verify"] = json!(false);
    m.error("rename_symbol", a.clone(), "unverified document version");
    a["path"] = json!("lib.go");
    write(root, "other.go", "fn y() {}");
    m.error("rename_symbol", a.clone(), "unverified gopls rename range");
    assert_eq!(
        fs::read_to_string(root.join("other.go")).unwrap(),
        "fn y() {}"
    );
    write(root, "other.go", BODY);
    m.tool("rename_symbol", a.clone());
    assert_eq!(
        fs::read_to_string(root.join("other.go")).unwrap(),
        "fn g() {}"
    );
    write(root, "target-uri", file_uri(&root.join("lib.go")));
    m.error("rename_symbol", a, "unverified document version");
}

fn agent_catalog(root: &Path) {
    let agent = || {
        Agent::spawn(
            command(root)
                .arg("--agent")
                .env("STRUCTURED_TOOLS_KEEP_WARM_SECS", "0"),
        )
    };
    let mut m = agent();
    let init = m.request("initialize", json!({}));
    assert_eq!(init["capabilities"]["tools"]["listChanged"], true);
    let list = |client: &mut Agent| {
        client.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .clone()
    };
    let first = list(&mut m);
    assert_eq!(first.len(), 7);
    assert!(first.iter().any(|t| t["name"] == "references"));
    assert!(!first.iter().any(|t| t["name"] == "referencing_symbols"));
    assert!(first.iter().any(|t| t["name"] == "load_tool"));
    let mut other = agent();
    let mut full = Agent::new(root);
    let all = list(&mut full);
    assert_eq!(all.len(), 25);
    let delete = "safe_delete_symbol";
    m.begin(delete, json!({"path":LIB,"name":"f"}));
    assert_eq!(m.recv()["error"]["code"], -32602);
    m.error("load_tool", json!({"tool":"unknown"}), "unknown");
    let args = json!({"tool":delete});
    m.begin("load_tool", args.clone());
    assert_eq!(m.recv()["method"], "notifications/tools/list_changed");
    assert_eq!(m.finish(false)["available"], delete);
    let updated = list(&mut m);
    assert_eq!(updated.len(), first.len() + 1);
    let schema = updated.iter().find(|t| t["name"] == delete).unwrap();
    assert_eq!(schema["annotations"]["destructiveHint"], true);
    assert!(all.contains(schema));
    assert_eq!(m.tool("load_tool", args)["available"], delete);
    assert_eq!(list(&mut other), first);
    assert!(!state(root).exists());
    assert_eq!(
        m.tool("references", json!({"path":LIB,"names":["f"]})),
        json!({"f":{"lib.rs":[1]}})
    );
    m.tool(delete, json!({"name":"f","path":LIB,"dry_run":true}));
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), BODY);
}

fn keep_warm(root: &Path) {
    let mut m = Agent::spawn(command(root).env("STRUCTURED_TOOLS_KEEP_WARM_SECS", "2"));
    assert_eq!(m.read(LIB), BODY);
    let before = m.status();
    drop(m);
    thread::sleep(Duration::from_millis(100));
    let mut next = Agent::new(root);
    assert_eq!(next.read(LIB), BODY);
    let after = next.status();
    assert_eq!(before["broker_pid"], after["broker_pid"]);
    assert_eq!(before["servers"][RA], after["servers"][RA]);
    drop(next);
    wait(|| root.join("exited").exists());
    empty(root);
    assert_eq!(Agent::new(root).status()["servers"], json!({}));
}

fn batches(root: &Path) {
    fs::create_dir(root.join("src")).unwrap();
    write(
        root,
        "src/other.rs",
        "use crate::f as alias;\nfn call() { alias(); }\n",
    );
    write(root, "src/other_test.rs", "fn call() { f(); }\n");
    write(root, "count-outlines", "");
    let mut m = Agent::new(root);
    let params = json!({"path":LIB,"names":["f","missing","Outer"],"within":"src","exclude_tests":true,"summary":true});
    let reply = m.request(
        "tools/call",
        json!({"name":"incoming_calls","arguments":params}),
    );
    assert_eq!(reply["isError"], false, "{reply}");
    let block = |i: usize| {
        serde_json::from_str::<Value>(reply["content"][i]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(block(0)["f"], json!({"declaration":1,"lines":0,"files":0}));
    assert!(block(0)["missing"]["error"].is_string());
    assert_eq!(block(1)["review"]["files_scanned"], 1);
    assert_eq!(
        block(1)["review"]["possible"]["f"],
        json!(["src/other.rs:2 fn call() { alias(); }"])
    );
    assert_eq!(
        fs::read_to_string(root.join("count-outlines"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    fs::create_dir(root.join("thirdparty")).unwrap();
    write(root, "thirdparty/broken.rs", [0xff]);
    let query = json!({"name":"incoming_calls","arguments":{"path":LIB,"names":["f"]}});
    let review = |m: &mut Agent| {
        let reply = m.request("tools/call", query.clone());
        let block = reply["content"][1]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(block).unwrap()["review"].clone()
    };
    let partial = review(&mut m);
    assert_eq!(partial["partial"], true);
    assert_eq!(partial["search_within"], json!(["thirdparty"]));
    assert!(partial["possible"]["f"].is_array());
    write(root, "src/gaps.rs", "f();\nf();\nf();\n");
    let hints = review(&mut m);
    let hints = hints["possible"]["f"].as_array().unwrap();
    assert_eq!(hints.len(), 5);
    assert_eq!(
        hints
            .iter()
            .filter(|v| v.as_str().unwrap().contains(' '))
            .count(),
        2
    );
    assert!(hints.iter().any(|v| v == "src/gaps.rs:3"));
    write(root, "src/broken.rs", [0xff]);
    assert!(review(&mut m).get("search_within").is_none());
    let q = json!({"path":LIB,"names":["Outer/f"],"verify":false});
    let rows = m.tool("incoming_calls", q.clone());
    assert_eq!(rows["Outer/f"]["calls"], json!({"lib.rs":[1]}));
    for (key, value, err) in [
        ("names", json!([]), "1 to 32"),
        ("names", json!(["f", "f"]), "duplicate"),
        ("name", json!("f"), "coordinates"),
        ("line", json!(0), "coordinates"),
        ("within", json!("../src"), "project-relative"),
        ("format", json!("full"), "compact"),
        ("summary", json!("yes"), "boolean"),
    ] {
        let mut bad = q.clone();
        bad[key] = value;
        m.error("incoming_calls", bad, err);
    }
    let out = command(root)
        .args(["calls", LIB, "f", "--summary", "--no-verify"])
        .env("STRUCTURED_TOOLS_KEEP_WARM_SECS", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        parsed["results"]["f"],
        json!({"declaration":1,"lines":1,"files":1})
    );
    assert!(parsed.get("review").is_none());
    for (flags, expected) in [
        (vec![], json!({"lib.rs":[1]})),
        (vec!["--root", ".", "--within", "src"], json!({})),
        (vec!["--source"], json!({"sites":{"lib.rs":[[1,[4],BODY]]}})),
        // The server echoes the selected declaration. A named query excludes it.
        (vec!["--usage"], json!({"call_like":{},"other":{}})),
    ] {
        let out = command(root)
            .args(["refs", LIB, "f"])
            .args(flags)
            .env("STRUCTURED_TOOLS_KEEP_WARM_SECS", "0")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            expected
        );
    }
}

fn reference_aliases(root: &Path) {
    write(root, "reference-aliases", "");
    let mut m = Agent::new(root);
    for (format, expected) in [
        ("occurrences", json!({"lib.rs":[1,1,1]})),
        ("sites", json!({"sites":{"lib.rs":[[1,[4,6,8],BODY]]}})),
        ("usage", json!({"call_like":{},"other":{"lib.rs":[1,1]}})),
        (
            "usage_source",
            json!({"call_like":{},"other":{"lib.rs":[1,1]},"other_sites":{"lib.rs":[[1,BODY]]}}),
        ),
    ] {
        let q = json!({"path":LIB,"name":"f","format":format});
        assert_eq!(m.tool("references", q), expected, "{format}");
    }
}

fn reference_batch(root: &Path) {
    fs::create_dir(root.join("src")).unwrap();
    let files = ["src/user.rs", "src/user_test.rs", "other.rs"].map(|file| {
        write(root, file, "   f();");
        file_uri(&root.join(file))
    });
    write(root, "reference-targets", files.join("\n"));
    write(root, "reference-aliases", "");
    write(root, "count-outlines", "");
    let mut m = Agent::new(root);
    let params =
        json!({"path":LIB,"names":["Outer/f","missing","f"],"within":"src","exclude_tests":true});
    let results = m.tool("references", params.clone());
    assert_eq!(results["Outer/f"], json!({"src/user.rs":[1]}));
    assert_eq!(results["Outer/f"], results["f"]);
    assert!(results["missing"]["error"].is_string());
    assert_eq!(
        fs::read_to_string(root.join("count-outlines"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    for (field, bad, error) in [
        ("names", json!([]), "1 to 16"),
        ("names", json!(vec!["f"; 17]), "1 to 16"),
        ("names", json!(["f", "f"]), "duplicate"),
        ("names", json!([" "]), "nonempty"),
        ("name", json!("f"), "coordinates"),
        ("line", json!(0), "coordinates"),
        ("format", json!("full"), "batches"),
        ("exclude_tests", json!("yes"), "boolean"),
        ("coverage", json!("yes"), "boolean"),
        ("within", json!("../src"), "project-relative"),
    ] {
        let mut args = params.clone();
        args[field] = bad;
        m.error("references", args, error);
    }
    let cli = |args: &[&str], success| {
        let out = command(root)
            .args(["refs", LIB])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let covered = cli(
        &[
            "f",
            "missing",
            "--within",
            "src",
            "--coverage",
            "--exclude-tests",
        ],
        false,
    );
    assert_eq!(covered["coverage"]["server"], RA);
    assert_eq!(covered["coverage"]["completeness"], "unknown");
    assert_eq!(covered["coverage"].get("indexing"), Some(&Value::Null));
    assert_eq!(covered["results"]["f"], results["f"]);
    assert!(covered["results"]["missing"]["error"].is_string());
    let compact = m.tool(
        "references",
        json!({"path":LIB,"name":"f","within":"src","format":"compact","coverage":true}),
    );
    assert_eq!(compact["coverage"], covered["coverage"]);
    assert_eq!(
        compact["results"],
        json!({"src/user.rs":[1],"src/user_test.rs":[1]})
    );
    let mixed = cli(
        &[
            "f",
            "missing",
            "--within",
            "src",
            "--exclude-tests",
            "--usage-source",
        ],
        false,
    );
    assert!(mixed["missing"]["error"].is_string());
    assert_eq!(
        mixed["f"],
        json!({"call_like":{"src/user.rs":[1]},"other":{}})
    );
    let full = cli(&["f", "Outer/f", "--usage-source", "--exclude-tests"], true);
    assert_eq!(full["f"], full["Outer/f"]);
    assert_eq!(
        full["f"],
        json!({"call_like":{"src/user.rs":[1],"other.rs":[1]},"other":{"lib.rs":[1,1]},"other_sites":{"lib.rs":[[1,BODY]]}})
    );
    for args in [
        vec!["--usage"],
        vec!["f", "--usage", "--source"],
        vec!["f", "--exclude-tests", "--exclude-tests"],
    ] {
        assert!(output(command(root).args(["refs", LIB]).args(args), false).contains("usage:"));
    }
}

fn inspect(root: &Path) {
    write(root, "pull", "");
    let mut m = Agent::new(root);
    let data = m.tool("read_symbol", json!({"path":LIB,"name":"f","context":true}));
    assert_eq!(data["source"], BODY);
    assert_eq!(data["context"]["line"], 1);
    assert_eq!(data["context"]["callers"], json!(["lib.rs:1 caller"]));
    assert_eq!(
        data["context"]["diagnostics"].as_array().unwrap().len(),
        1,
        "{data}"
    );
}

fn extraction(root: &Path) {
    write(root, "pull", "");
    let mut m = Agent::new(root);
    let mut args = json!({"path":LIB,"line":0,"end_line":0});
    let action = "extract_function";
    let preview = m.tool(action, args.clone());
    assert!(preview.get("feedback").is_none());
    assert_eq!(preview["changes"][0]["before"], BODY);
    assert_eq!(preview["changes"][0]["line"], 1);
    let path = root.join(LIB);
    assert_eq!(fs::read_to_string(&path).unwrap(), BODY);
    args["preview_id"] = preview["preview_id"].clone();
    write(root, LIB, format!("{BODY}\n// changed"));
    m.error(action, args.clone(), "preview again");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{BODY}\n// changed")
    );
    write(root, LIB, BODY);
    write(root, "other.rs", BODY);
    write(root, "target-uri", uri(root).replace("lib.rs", "other.rs"));
    m.error(action, args.clone(), "only the source file");
    fs::remove_file(root.join("target-uri")).unwrap();
    write(root, "command-only", "");
    m.error(action, args.clone(), "command-only");
    fs::remove_file(root.join("command-only")).unwrap();
    m.error(
        action,
        json!({"path":LIB,"line":0,"end_line":0,"end_character":99}),
        "outside line",
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), BODY);
    assert_eq!(m.tool(action, args)["feedback"], json!({"checked":1}));
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        preview["changes"][0]["after"].as_str().unwrap()
    );
}

fn feedback(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    let mut m = Agent::new(root);
    let name = "replace_symbol_body";
    let args = json!({"path":LIB,"name":"f","content":"fn f() { bad() }"});
    let mut preview = args.clone();
    preview["dry_run"] = json!(true);
    let result = m.tool(name, preview);
    assert!(result.get("feedback").is_none());
    m.tool("rename_preview", rename());
    let mut off = args.clone();
    off["feedback"] = json!("false");
    m.error(name, off.clone(), "boolean feedback");
    off["feedback"] = json!(false);
    assert!(m.tool(name, off).get("feedback").is_none());
    assert_eq!(fs::read_to_string(root.join("observe")).unwrap(), "");
    write(root, LIB, BODY);
    let result = m.tool(name, args.clone());
    assert_eq!(result["applied"], true);
    assert_eq!(
        result["feedback"],
        json!({"checked":1,"new":["lib.rs:1 error missing value"]})
    );
    assert_eq!(
        fs::read_to_string(root.join("observe")).unwrap(),
        "\"fn f() {}\"\n\"fn f() { bad() }\"\n"
    );
    write(root, LIB, BODY);
    let edit = json!({"path":LIB,"name":"f","content":"fn f(x: i32) {}"});
    assert_eq!(
        m.tool(name, edit.clone())["feedback"],
        json!({"checked":1,"check_callers":true})
    );
    write(root, LIB, BODY);
    write(root, "caller.rs", "fn entry() { f(); }");
    assert_eq!(
        m.tool(name, edit)["feedback"],
        json!({"checked":1,"check_callers":true,
            "callers":{"checked":1,"new":["caller.rs:1 error missing value"]}})
    );
    fs::remove_file(root.join("caller.rs")).unwrap();
    write(root, LIB, BODY);
    write(root, "baseline-error", "");
    let result = m.tool(name, args.clone());
    assert_eq!(
        result["feedback"],
        json!({"checked":0,"unchecked":1,"current":["lib.rs:1 error missing value","lib.rs:1 warning existing"]})
    );
    fs::remove_file(root.join("baseline-error")).unwrap();
    write(root, LIB, BODY);
    write(root, "post-error", "");
    let result = m.tool(name, args);
    assert_eq!(result["applied"], true);
    assert_eq!(result["feedback"], json!({"checked":0,"unchecked":1}));
    assert_eq!(
        fs::read_to_string(root.join(LIB)).unwrap(),
        "fn f() { bad() }"
    );
}

fn feedback_push(root: &Path) {
    write(root, "push", "");
    write(root, "late-clear", "");
    let mut m = Agent::new(root);
    let out = m.tool(
        "insert_after_symbol",
        json!({"path":LIB,"name":"f","content":" // bad"}),
    );
    assert_eq!(
        out["feedback"],
        json!({"checked":1,"new":["lib.rs:1 error missing value"]})
    );
}

fn feedback_editor(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    write(root, LIB, "fn d() {}");
    let mut opts = init(root);
    opts["capabilities"] = json!({"workspace":{"applyEdit":true}});
    let mut e = Editor::new(root, opts);
    e.open(&uri(root), 1, BODY);
    e.status();
    let mut m = Agent::new(root);
    m.begin("rename_symbol", rename());
    let req = e.recv();
    assert_eq!(req["method"], "workspace/applyEdit");
    e.send(json!({"id":req["id"],"result":{"applied":true}}));
    e.change(&uri(root), 2, json!({"text":"fn g() {}"}));
    let out = m.finish(false);
    assert_eq!(out["via"], "editor");
    assert_eq!(
        out["feedback"],
        json!({"checked":1,"new":["lib.rs:1 error missing value"]})
    );
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), "fn d() {}");
    m.begin(
        "rename_symbol",
        json!({"path":LIB,"name":"f","new_name":"h"}),
    );
    let req = e.recv();
    e.send(json!({"id":req["id"],"result":{"applied":true}}));
    let stale = m.finish(false);
    assert_eq!(stale["feedback"], json!({"checked":0,"unchecked":1}));
    assert_eq!(stale["applied"], true);
}

fn feedback_rename(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    let mut paths = vec![uri(root)];
    for file in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        write(root, file, BODY);
        paths.push(file_uri(&root.join(file)));
    }
    write(root, "rename-targets", paths.join("\n"));
    let mut m = Agent::new(root);
    let out = m.tool("rename_symbol", rename());
    assert_eq!(out["file_count"], 5);
    assert_eq!(out["feedback"]["checked"], 4);
    assert_eq!(out["feedback"]["unchecked"], 1);
    let new = out["feedback"]["new"].as_array().unwrap();
    assert_eq!(new.len(), 4);
    assert!(new.contains(&json!("lib.rs:1 error missing value")));
    assert_eq!(
        fs::read_to_string(root.join("observe"))
            .unwrap()
            .lines()
            .count(),
        8
    );
}

fn review(root: &Path) {
    write(
        root,
        LIB,
        "fn f() {}\n#[cfg(feature = \"extra\")]\nmod extra;\nfn h(){ f() }\n",
    );
    write(
        root,
        "extra.rs",
        "fn call() { f::<u8>(); }\nfn next() { ff(); }\n",
    );
    write(root, "other.rs", "fn f() {}\n");
    fs::create_dir(root.join("target")).unwrap();
    write(root, "target/ignore.rs", BODY);
    #[cfg(unix)]
    {
        write(base(root), "outside.rs", BODY);
        std::os::unix::fs::symlink(base(root).join("outside.rs"), root.join("link.rs")).unwrap();
    }
    let mut m = Agent::new(root);
    let mut blocks = |name: &str, args: Value| {
        let reply = m.request("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(reply["isError"], false, "{reply}");
        reply["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| serde_json::from_str::<Value>(b["text"].as_str().unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    let calls = blocks("incoming_calls", pos(LIB));
    assert_eq!(calls[0], json!({"lib.rs":[1]}));
    assert_eq!(
        calls[1],
        json!({"review":{"possible_cfg":{"extra.rs":[1]}}})
    );
    assert_eq!(
        blocks(
            "incoming_calls",
            json!({"path":LIB,"name":"f","verify":false})
        )
        .len(),
        1
    );
    let mut dry = rename();
    dry["dry_run"] = json!(true);
    let proposed = blocks("rename_symbol", dry);
    let preview = blocks("rename_preview", rename());
    assert_eq!(proposed[1], preview[1]);
    assert!(preview[0]["documentChanges"].is_array());
    assert!(preview[0].get("review").is_none());
    assert!(
        fs::read_to_string(root.join(LIB))
            .unwrap()
            .starts_with("fn f")
    );
    let mut coords = pos(LIB);
    coords["new_name"] = json!("g");
    let result = blocks("rename_symbol", coords);
    assert_eq!(
        result[0],
        json!({"via":"disk","applied":true,"file_count":1,"feedback":{"checked":0,"unchecked":1}})
    );
    assert_eq!(result[1], preview[1]);
    assert_eq!(result[1]["review"]["possible_cfg"]["extra.rs"], json!([1]));
    assert_eq!(result[1]["review"]["remaining"]["other.rs"], json!([1]));
    assert!(
        !result[1].to_string().contains("ignore.rs") && !result[1].to_string().contains("link.rs")
    );
    assert!(
        fs::read_to_string(root.join("extra.rs"))
            .unwrap()
            .contains("f::<")
    );
    assert!(
        fs::read_to_string(root.join(LIB))
            .unwrap()
            .contains("fn g()")
    );
    let mut full = rename();
    full["format"] = json!("full");
    full["verify"] = json!(false);
    write(root, LIB, BODY);
    let explicit = blocks("rename_symbol", full);
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0]["files"], json!([uri(root)]));
    write(root, LIB, BODY);
    write(root, "many.rs", "f();\n".repeat(50));
    let clipped = blocks("rename_preview", rename());
    assert_eq!(clipped[1]["review"]["truncated"], true);
    write(root, "many.rs", [0xff]);
    let partial = blocks("rename_preview", rename());
    assert_eq!(partial[1]["review"]["partial"], true);
    for tool in ["incoming_calls", "rename_symbol", "rename_preview"] {
        m.error(
            tool,
            json!({"path":LIB,"name":"f","verify":0}),
            "expected boolean verify",
        );
    }
}

fn sharing(root: &Path) {
    write(root, "pair", "");
    write(root, LIB, "fn f() {}\n// 🦀");
    write(base(root), "outside.rs", "secret");
    let (mut a, mut b) = (Agent::new(root), Agent::new(root));
    assert_eq!(a.status()["servers"], json!({}));
    a.begin("hover", pos(LIB));
    wait(|| root.join("pending").exists());
    assert_eq!(b.read(LIB), BODY);
    write(root, LIB, "fn y() {}");
    b.error(
        "symbols",
        json!({"path":LIB}),
        "changed during another query",
    );
    write(root, LIB, "fn f() {}\n// 🦀");
    let right = b.tool("hover", json!({"path":LIB,"line":1,"character":0}));
    let left = a.finish(false);
    assert_eq!(left["params"]["position"]["line"], 0);
    assert_eq!(right["params"]["position"]["line"], 1);
    assert_eq!(left["pid"], right["pid"]);
    assert_eq!(a.status()["servers"][RA], left["pid"]);
    drop(a);
    let outside = json!({"root":".","path":"../outside.rs"});
    b.error("symbols", outside, "outside project root");
    b.error("definition", pos(LIB), "closed stdout");
    assert_eq!(b.status()["servers"], json!({}));
    assert_eq!(b.read(LIB), BODY);
    assert_ne!(b.status()["servers"][RA], left["pid"]);
    drop(b);
    wait(|| root.join("exited").exists());
    assert!(root.join("shutdown").exists());
    assert_eq!(Agent::new(root).status()["servers"], json!({}));
    let mut home = fs::read_dir(base(root).join("home")).unwrap();
    assert!(home.next().is_none())
}
fn timeout(root: &Path) {
    write(root, "hold", "");
    let mut m = short(root);
    let mut peer = Agent::new(root);
    m.error("references", pos(LIB), "language server request timed out");
    wait(|| root.join("cancelled").exists());
    let before = peer.status();
    assert!(before["servers"][RA].is_number());
    assert_eq!(peer.read(LIB), BODY);
    assert_eq!(before, peer.status())
}
fn disconnect(root: &Path) {
    write(root, "hold", "");
    let mut m = Agent::new(root);
    m.begin("references", pos(LIB));
    wait(|| root.join("waiting").exists());
    m.0.kill().unwrap();
    wait(|| root.join("exited").exists())
}
fn initializing(root: &Path) {
    let file = fs::File::create(root.join("stall")).unwrap();
    file.lock().unwrap();
    let mut m = Agent::new(root);
    m.begin("symbols", json!({"path":LIB}));
    wait(|| root.join("blocked").exists());
    m.0.kill().unwrap();
    empty(root);
    let init = fs::File::open(root.join("initializing")).unwrap();
    init.try_lock().unwrap()
}

fn state(root: &Path) -> PathBuf {
    #[cfg(unix)]
    let name = format!("structured-tools-{}", rustix::process::geteuid().as_raw());
    #[cfg(windows)]
    let name = "structured-tools";
    base(root).join(name)
}
fn empty(root: &Path) {
    let dir = state(root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(dir.symlink_metadata().unwrap().mode() & 0o777, 0o700);
    }
    wait(|| fs::read_dir(&dir).unwrap().next().is_none())
}
fn address(root: &Path) -> PathBuf {
    let find = || {
        fs::read_dir(state(root))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "addr"))
    };
    wait(|| find().is_some());
    find().unwrap()
}
fn recovery(root: &Path) {
    let mut broker = command(root).arg("--broker").arg(root).spawn().unwrap();
    let path = address(root);
    let mut m = Agent::new(root);
    assert_eq!(m.status()["broker_pid"], broker.id());
    broker.kill().unwrap();
    broker.wait().unwrap();
    let dead = fs::read(&path).unwrap();
    let stale =
        ["addr", "tmp", "lock"].map(|ext| state(root).join(format!("0123456789abcdef.{ext}")));
    for file in &stale {
        fs::write(file, "obsolete").unwrap()
    }
    assert_eq!(m.read(LIB), BODY);
    assert_ne!(fs::read(path).unwrap(), dead);
    assert!(stale.iter().all(|p| !p.exists()))
}
fn contention(root: &Path) {
    let mut m = Agent::new(root);
    m.status();
    let path = address(root);
    drop(m);
    empty(root);
    let lock = fs::File::create(path.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    fs::write(&path, "stale").unwrap();
    let status = command(root).arg("--broker").arg(root).status().unwrap();
    assert!(status.success());
    assert_eq!(fs::read(&path).unwrap(), b"stale");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut record = [0; 34];
    record[..2].copy_from_slice(&listener.local_addr().unwrap().port().to_be_bytes());
    fs::write(&path, record).unwrap();
    let mut m = Agent::new(root);
    m.begin("status", json!({"path":"."}));
    for _ in 0..3 {
        wait(|| listener.accept().is_ok())
    }
    fs::remove_file(path).unwrap();
    drop(lock);
    assert_eq!(m.finish(false)["servers"], json!({}))
}

fn exe(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", env::consts::EXE_SUFFIX))
}
fn install(dir: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let dest = exe(dir, name);
    fs::hard_link(driver(), &dest).unwrap();
    dest
}
fn discovery(root: &Path) {
    let home = base(root).join("home");
    install(
        &home.join(".vscode/extensions/llvm-vs-code-extensions.vscode-clangd-1.0.0/bin"),
        "clangd",
    );
    install(&home.join(".cargo/bin"), RA);
    let mut m = Agent::spawn(launch(root, &binary()).env_remove("STRUCTURED_TOOLS_NO_TOOL_DIRS"));
    let st = m.status();
    assert_eq!(st["available"].as_array().unwrap().len(), 1);
    assert_eq!(st["available"][0]["name"], RA)
}
fn warnings(root: &Path) {
    let one = install(&base(root).join("installs"), RA);
    let two = install(&base(root).join("shims"), RA);
    let mut cmd = command(root);
    cmd.env("STRUCTURED_TOOLS_RUST_ANALYZER", one);
    let mut m = Agent::spawn(&mut cmd);
    assert_eq!(m.read(LIB), BODY);
    let (e, _) = Editor::start(cmd.args(["lsp", "--"]).arg(two), init(root));
    let notice = e.recv();
    assert_eq!(notice["method"], "window/showMessage");
    assert_eq!(notice["params"]["type"], 2);
    let msg = notice["params"]["message"].as_str().unwrap();
    for word in ["installs", "shims", "STRUCTURED_TOOLS_RUST_ANALYZER"] {
        assert!(msg.contains(word))
    }
    let st = m.status();
    assert_eq!(st["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(st["warnings"], json!([msg]))
}

fn shim(root: &Path, tool: &str) -> Command {
    let dir = base(root).join("shims");
    let exe = if tool.is_empty() {
        binary()
    } else {
        exe(&dir, tool)
    };
    let mut cmd = launch(root, &exe);
    let local = root.join("node_modules/.bin");
    let path = env::join_paths([local, dir.clone(), base(root).join("real")]).unwrap();
    cmd.env("PATH", path)
        .env("STRUCTURED_TOOLS_SHIM_DIR", dir)
        .env("STRUCTURED_TOOLS_CONFIG", base(root).join("user.json"));
    cmd
}
fn setup(root: &Path, tools: &[&str]) {
    for name in tools {
        install(&base(root).join("real"), name);
    }
    let cfg =
        json!({"servers":{"synth-lsp":{"command":["synth-lsp","--stdio"],"extensions":["synth"]}}});
    write(base(root), "user.json", cfg.to_string())
}
fn output(cmd: &mut Command, ok: bool) -> String {
    let o = cmd.output().unwrap();
    assert_eq!(o.status.success(), ok, "{o:?}");
    String::from_utf8(if ok { o.stdout } else { o.stderr }).unwrap()
}
fn cli(root: &Path, args: &str, ok: bool) -> String {
    output(shim(root, "").arg("shim").args(args.split_whitespace()), ok)
}
fn shims(root: &Path) {
    let dir = base(root).join("shims");
    let ra = exe(&dir, RA);
    setup(root, &[RA, "synth-lsp", "ruff", "pyright-langserver"]);
    install(&root.join("node_modules/.bin"), "zls");
    assert_eq!(
        Path::new(cli(root, "dir", true).trim()),
        dir.to_str().unwrap().trim_start_matches(r"\\?\")
    );
    let dry = cli(root, "sync --dry-run", true);
    assert!(dry.contains("+ rust-analyzer") && dry.contains("+ synth-lsp"));
    assert!(!dry.contains("+ ruff") && !dry.contains("+ zls") && !dir.exists());
    cli(root, "sync", true);
    assert!(ra.exists() && exe(&dir, "synth-lsp").exists());
    assert!(cli(root, "add pyright", true).contains("promoted pyright-langserver"));
    assert!(cli(root, "add gopls", false).contains("cannot add shim"));
    cli(root, "add ruff", true);
    assert!(exe(&dir, "ruff").exists());
    assert!(cli(root, "status", true).contains("rust-analyzer"));
    for name in ["synth-lsp", "pyright-langserver"] {
        fs::remove_file(exe(&base(root).join("real"), name)).unwrap()
    }
    cli(root, "sync --prune", true);
    assert!(!exe(&dir, "synth-lsp").exists() && exe(&dir, "pyright-langserver").exists());
    cli(root, "remove pyright", true);
    assert!(!exe(&dir, "pyright-langserver").exists());
    let manifest = dir.join(".structured-tools-shims.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    data["shims"]["ruff"]["source_version"] = json!("0.0.0-old");
    fs::write(&manifest, data.to_string()).unwrap();
    assert!(cli(root, "sync", true).contains("ruff (updated)"));
    let len = fs::symlink_metadata(&ra).unwrap().len() as usize;
    fs::remove_file(&ra).unwrap();
    fs::write(&ra, vec![b'X'; len]).unwrap();
    assert!(cli(root, "sync", false).contains("conflict"));
    cli(root, "remove rust-analyzer", false);
    assert!(fs::read(ra).unwrap().iter().all(|&b| b == b'X'));
    fs::write(manifest, "{").unwrap();
    assert!(output(shim(root, "ruff").arg("--version"), false).contains("parsing"))
}

fn launchers(root: &Path) {
    setup(root, &[RA, "synth-lsp"]);
    cli(root, "sync", true);
    install(&root.join("node_modules/.bin"), RA);
    let (mut e, info) = Editor::start(&mut shim(root, RA), init(root));
    assert_eq!(info["upstream"], "1");
    let path = info["path"].as_str().unwrap();
    assert!(!env::split_paths(path).any(|p| p.ends_with("shims")));
    assert!(Path::new(info["exe"].as_str().unwrap()).ends_with(exe(Path::new("real"), RA)));
    let mut m = Agent::spawn(&mut shim(root, ""));
    assert_eq!(m.read(LIB), BODY);
    let st = m.status();
    assert_eq!(st["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(st["sessions"][0]["pid"], info["pid"]);
    assert_eq!(st["sessions"][0]["editors"], 1);
    e.request("shutdown", Value::Null);
    drop(e);
    drop(m);
    empty(root);
    write(root, "app.synth", BODY);
    let mut m = Agent::spawn(&mut shim(root, ""));
    assert_eq!(m.read("app.synth"), BODY);
    let (_, info) = Editor::start(shim(root, "synth-lsp").arg("--stdio"), init(root));
    assert_eq!(info["pid"], m.status()["sessions"][0]["pid"]);
    assert_eq!(info["argv"], json!(["--stdio"]))
}
fn passthrough(root: &Path) {
    setup(root, &[RA, "ruff"]);
    cli(root, "sync", true);
    cli(root, "add ruff", true);
    for arg in "--version --help --print-config-schema --socket=9999 --".split_whitespace() {
        let out = output(shim(root, RA).arg(arg), true);
        assert_eq!(out.trim(), format!("passthrough:{arg}"))
    }
    let mut child = shim(root, "ruff")
        .args(["check", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"x = 1").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let checked = String::from_utf8(out.stdout).unwrap();
    assert_eq!(checked.trim(), "checked:x = 1");
    let code = shim(root, RA).args(["exit-code", "42"]).status().unwrap();
    assert_eq!(code.code(), Some(42));
    let mut cmd = shim(root, RA);
    cmd.env("STRUCTURED_TOOLS_PASSTHROUGH", "1")
        .env("PRINT_ONLY", "1");
    assert_eq!(output(&mut cmd, true).trim(), "forced");
    for (key, value, why) in [
        ("UPSTREAM", "1", "recursive"),
        ("SHIM_DEPTH", "2", "depth limit"),
    ] {
        let mut cmd = shim(root, RA);
        cmd.env(format!("STRUCTURED_TOOLS_{key}"), value)
            .arg("--version");
        assert!(output(&mut cmd, false).contains(why))
    }
    let mut e = Editor::spawn(
        shim(root, "")
            .args(["lsp", "--", "missing-lsp"])
            .stderr(Stdio::null()),
    );
    e.send(json!({"id":42,"method":"initialize","params":init(root)}));
    e.0.stdin.take();
    let err = e.recv();
    assert_eq!(err["id"], 42);
    assert_eq!(err["error"]["code"], -32603);
    assert_eq!(err["error"]["data"]["retry"], false);
    assert!(!e.0.wait().unwrap().success())
}

fn impact(root: &Path) {
    write(root, "consumer.rs", "v= f();\nuse_value(v);");
    write(root, "consumer_test.rs", "   f();");
    let paths = ["consumer.rs", "consumer_test.rs"].map(|p| file_uri(&root.join(p)));
    write(root, "reference-targets", paths.join("\n"));
    let mut m = Agent::new(root);
    for name in ["symbols", "references"] {
        m.error(
            name,
            json!({"path":LIB, "_snapshot":"stale"}),
            "save editor changes and retry",
        );
    }
    let params = json!({"path":LIB, "name":"f","format":"impact"});
    let row = m.tool("references", params.clone());
    assert_eq!(
        row,
        json!({
            "uses":["consumer.rs:1 v= f();  +1 use_value(v);"],
            "tests":["consumer_test.rs:1 f();"]
        })
    );
    let mut excluded = params;
    excluded["exclude_tests"] = json!(true);
    assert_eq!(m.tool("references", excluded)["tests"], json!([]));
    let out = output(command(root).args(["impact", LIB, "f"]), true);
    assert!(
        out.contains("consumer.rs:1 v= f();  +1 use_value(v);"),
        "{out}"
    );
    assert!(out.contains("test consumer_test.rs:1 f();"), "{out}");
    let failed = output(command(root).args(["impact", LIB, "missing"]), false);
    assert!(failed.contains("missing"), "{failed}");
}

fn local_commands(root: &Path) {
    // No broker or language server should be needed to read a disk file.
    let read = |args: &[&str], ok| output(command(root).args(["peek", LIB]).args(args), ok);
    assert_eq!(read(&["f"], true), "1-1 f\nfn f() {}\n");
    assert!(read(&["f", "f"], false).contains("usage:"));
    assert!(read(&["--match", "missing"], false).contains("no matching"));
    write(root, LIB, format!("fn f() {{ /*{}*/ }}", "x".repeat(9000)));
    assert!(read(&["f"], true).contains("bytes omitted"));
    assert!(read(&["f", "--full"], true).contains(&"x".repeat(9000)));
    let verify = |arg| {
        command(root)
            .args(["verify", "--"])
            .arg(binary())
            .arg(arg)
            .output()
            .unwrap()
    };
    let ok = verify("--version");
    assert!(ok.status.success());
    assert_eq!(
        String::from_utf8(ok.stdout).unwrap().trim(),
        "exit 0 (1 line omitted)"
    );
    let bad = verify("--invalid");
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        String::from_utf8(bad.stdout)
            .unwrap()
            .contains("unknown argument")
    );
    assert!(!state(root).exists());
}

fn rename_cli(root: &Path) {
    let rename = |args: &[&str]| -> Value {
        let s = output(
            command(root)
                .args(["rename", LIB, "Outer/f", "g"])
                .args(args),
            true,
        );
        serde_json::from_str(&s).unwrap()
    };
    let preview = rename(&[]);
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["file_count"], 1);
    assert_eq!(preview["sites"][LIB][0], 1);
    fs::create_dir(root.join("sub")).unwrap();
    let nested = output(
        command(root)
            .current_dir(root.join("sub"))
            .args(["rename", "../lib.rs", "Outer/f", "g"]),
        true,
    );
    let nested: Value = serde_json::from_str(&nested).unwrap();
    assert_eq!(nested["sites"], preview["sites"]);
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), BODY);
    assert!(rename(&["--full"])["documentChanges"].is_array());
    let reply = rename(&["--apply"]);
    assert_eq!(reply["applied"], true);
    assert_eq!(reply["file_count"], 1);
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), "fn g() {}");
}
