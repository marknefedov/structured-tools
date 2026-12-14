use super::*;

const REPLACE: &str = "replace_symbol_body";
const EDIT: &str = "fn f(x: i32) {}";
const CALLER: &str = "fn entry() { f(); }";

fn signature() -> Value {
    json!({"path":LIB,"name":"f","content":EDIT})
}

pub(super) fn caller_aliases(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    write(root, "reference-aliases", "");
    write(root, "one.rs", CALLER);
    write(root, "two.rs", CALLER);
    write(base(root), "outside.rs", CALLER);
    let one = file_uri(&root.join("one.rs"));
    let paths = [
        file_uri(&base(root).join("outside.rs")),
        one.replace("one.rs", "%6Fne.rs"),
        one,
        file_uri(&root.join("two.rs")),
    ];
    write(root, "reference-targets", paths.join("\n"));
    let out = Agent::new(root).tool(REPLACE, signature());
    assert_eq!(
        out["feedback"]["callers"],
        json!({"checked":2,"new":["one.rs:1 error missing value","two.rs:1 error missing value"]})
    );
}

pub(super) fn caller_partial(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    write(root, "slow-caller", "");
    let paths = ["a.rs", "b.rs", "c.rs"].map(|file| {
        write(root, file, CALLER);
        file_uri(&root.join(file))
    });
    write(root, "reference-targets", paths.join("\n"));
    let out = Agent::new(root).tool(REPLACE, signature());
    assert_eq!(out["applied"], true);
    assert!(root.join("cancelled").exists());
    assert_eq!(
        out["feedback"]["callers"],
        json!({"checked":1,"unchecked":2,"new":["b.rs:1 error missing value"],
            "current":["a.rs:1 error missing value","a.rs:1 warning existing"]})
    );
}

fn open(root: &Path) -> Editor {
    write(root, "caller.rs", CALLER);
    let mut opts = init(root);
    opts["capabilities"] = json!({"workspace":{"applyEdit":true}});
    let mut e = Editor::new(root, opts);
    e.open(&uri(root), 1, BODY);
    e
}

fn acknowledge(m: &mut Agent, e: &mut Editor) {
    m.begin(REPLACE, signature());
    let req = e.recv();
    assert_eq!(req["method"], "workspace/applyEdit");
    e.send(json!({"id":req["id"],"result":{"applied":true}}));
}

pub(super) fn caller_push(root: &Path) {
    write(root, "push", "");
    write(root, "caller-push", "");
    let mut e = open(root);
    let caller = file_uri(&root.join("caller.rs"));
    e.open(&caller, 1, CALLER);
    assert_eq!(e.recv()["params"]["uri"], uri(root));
    assert_eq!(e.recv()["params"]["uri"], caller);
    let mut m = Agent::new(root);
    acknowledge(&mut m, &mut e);
    e.change(&uri(root), 2, json!({"text":EDIT}));
    assert_eq!(e.recv()["params"]["uri"], uri(root));
    // The caller's own document version has not changed. Its cached report
    // must not be used until the server publishes against the new signature.
    thread::sleep(Duration::from_millis(100));
    e.notify("test/diagnostics", json!({"textDocument":{"uri":caller}}));
    assert_eq!(e.recv()["params"]["uri"], caller);
    assert_eq!(
        m.finish(false)["feedback"]["callers"],
        json!({"checked":1,"new":["caller.rs:1 error missing value"]})
    );
    e.change(&uri(root), 3, json!({"text":BODY}));
    assert_eq!(e.recv()["params"]["uri"], uri(root));
    e.notify("test/diagnostics", json!({"textDocument":{"uri":caller}}));
    assert_eq!(e.recv()["params"]["uri"], caller);
    acknowledge(&mut m, &mut e);
    e.change(&uri(root), 4, json!({"text":EDIT}));
    assert_eq!(e.recv()["params"]["uri"], uri(root));
    assert_eq!(
        m.finish(false)["feedback"]["callers"],
        json!({"checked":0,"unchecked":1})
    );
}

pub(super) fn caller_delayed(root: &Path) {
    write(root, "pull", "");
    write(root, "observe", "");
    let mut e = open(root);
    e.status();
    let mut m = Agent::new(root);
    acknowledge(&mut m, &mut e);
    thread::sleep(Duration::from_millis(150));
    e.change(&uri(root), 2, json!({"text":EDIT}));
    assert_eq!(
        m.finish(false)["feedback"]["callers"],
        json!({"checked":1,"new":["caller.rs:1 error missing value"]})
    );
    e.change(&uri(root), 3, json!({"text":BODY}));
    e.status();
    acknowledge(&mut m, &mut e);
    let out = m.finish(false);
    assert_eq!(out["applied"], true);
    assert_eq!(out["feedback"]["checked"], 0);
    assert_eq!(
        out["feedback"]["callers"],
        json!({"checked":0,"unchecked":1})
    );
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), BODY);
}
