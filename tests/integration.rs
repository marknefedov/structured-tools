//! Runs the real binary against a scripted language server.
//!
//! This executable is also that server: `integration --server`. It treats every
//! `word` outside a `#` comment as the same symbol, except on lines that end in
//! `# other`, and it reports calls whose argument count differs from the `def`.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use std::{env, fs, thread};

fn main() {
    if env::args().any(|a| a == "--server") {
        return server();
    }
    let tests: &[(&str, fn())] = &[
        ("def_and_show", def_and_show),
        ("find_by_keywords", find_by_keywords),
        ("refs_and_pipes", refs_and_pipes),
        ("names_in_strings", names_in_strings),
        ("outside_edits", outside_edits),
        ("callers", callers),
        ("rename_many", rename_many),
        ("rename_is_all_or_nothing", rename_is_all_or_nothing),
        ("ambiguous_names", ambiguous_names),
        ("check_finds_broken_callers", check_finds_broken_callers),
        ("server_failures", server_failures),
        ("slow_server", slow_server),
        (
            "servers_inside_the_repository",
            servers_inside_the_repository,
        ),
        ("background_process", background_process),
    ];
    let filter = env::args().skip(1).find(|a| !a.starts_with('-'));
    let mut failed = 0;
    for (name, test) in tests {
        if filter.as_ref().is_some_and(|f| !name.contains(f.as_str())) {
            continue;
        }
        let ok = std::panic::catch_unwind(test).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        failed += usize::from(!ok);
    }
    println!("test result: {failed} failed");
    std::process::exit(i32::from(failed > 0));
}

// ---- The scripted server ----

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != ".git" {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "py") {
            out.push(path);
        }
    }
}

/// Start and end of every word on a line, in UTF-16 units, without comments.
fn words(line: &str) -> Vec<(usize, usize, String)> {
    let (mut out, mut at, mut word) = (vec![], 0, String::new());
    for c in line.split('#').next().unwrap().chars().chain([' ']) {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else if !word.is_empty() {
            let len = word.encode_utf16().count();
            out.push((at - len, at, std::mem::take(&mut word)));
        }
        at += c.len_utf16();
    }
    out
}

fn to_uri(path: &Path) -> String {
    let text = path.to_str().unwrap().replace('\\', "/");
    let gap = if text.starts_with('/') { "" } else { "/" };
    format!("file://{gap}{text}")
}

fn to_path(uri: &str) -> PathBuf {
    let path = uri.strip_prefix("file://").unwrap().replace("%3A", ":");
    let drive = path.strip_prefix('/').filter(|_| cfg!(windows));
    drive.unwrap_or(&path).into()
}

fn arguments(line: &str, name: &str) -> Option<usize> {
    let open = format!("{name}(");
    let rest = &line[line.find(&open)? + open.len()..];
    let list = &rest[..rest.find(')')?];
    Some(list.split(',').filter(|a| !a.trim().is_empty()).count())
}

fn receive(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        if let Some(n) = line.strip_prefix("Content-Length: ") {
            length = n.trim().parse().unwrap();
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).ok()
}

fn uses(files: &[PathBuf], name: &str) -> Vec<Value> {
    let mut out = vec![];
    for file in files {
        for (i, line) in fs::read_to_string(file).unwrap().lines().enumerate() {
            if line.ends_with("# other") {
                continue;
            }
            for (a, b, _) in words(line).iter().filter(|w| w.2 == name) {
                out.push(json!({"uri":to_uri(file),"range":{
                    "start":{"line":i,"character":a},"end":{"line":i,"character":b}}}));
            }
        }
    }
    out
}

fn line_at(uri: &Value, row: &Value) -> String {
    let text = fs::read_to_string(to_path(uri.as_str().unwrap())).unwrap();
    let row = row.as_u64().unwrap() as usize;
    text.lines().nth(row).unwrap().to_owned()
}

fn target(params: &Value) -> Option<String> {
    let at = &params["position"];
    let line = line_at(&params["textDocument"]["uri"], &at["line"]);
    let column = at["character"].as_u64().unwrap() as usize;
    let hit = words(&line)
        .into_iter()
        .find(|w| w.0 <= column && column <= w.1);
    hit.map(|w| w.2)
}

fn problems(files: &[PathBuf], uri: &str) -> Vec<Value> {
    let mut items = vec![];
    let all: Vec<_> = files
        .iter()
        .map(|f| fs::read_to_string(f).unwrap())
        .collect();
    let all = all.join("\n");
    let text = fs::read_to_string(to_path(uri)).unwrap();
    for (i, line) in text.lines().enumerate() {
        for (a, b, name) in words(line) {
            let head = format!("def {name}(");
            let declared = all.lines().find(|l| l.starts_with(&head));
            let want = declared.and_then(|l| arguments(l, &name));
            let got = arguments(line, &name);
            if let (Some(want), Some(got)) = (want, got)
                && want != got
            {
                items.push(
                    json!({"severity":1,"message":format!("{name} takes {want}"),
                    "range":{"start":{"line":i,"character":a},"end":{"line":i,"character":b}}}),
                );
            }
        }
    }
    items
}

fn server() {
    let mode = env::var("MOCK").unwrap_or_default();
    if mode == "broken" {
        eprintln!("mock: needs Node 99");
        std::process::exit(3);
    }
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut root = PathBuf::new();
    while let Some(message) = receive(&mut input) {
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let mut files = vec![];
        if method == "initialize" {
            root = to_path(params["rootUri"].as_str().unwrap());
            if mode == "slow" {
                thread::sleep(Duration::from_secs(3));
            }
        }
        sources(&root, &mut files);
        let hits = || target(params).map_or(vec![], |name| uses(&files, &name));
        let result = match method {
            "initialize" => json!({"capabilities":{"referencesProvider":true,
                "renameProvider":true,"diagnosticProvider":{}}}),
            "textDocument/references" => json!(hits()),
            "textDocument/rename" => {
                let mut changes = json!({});
                for place in hits() {
                    let rows = &mut changes[place["uri"].as_str().unwrap()];
                    if rows.is_null() {
                        *rows = json!([]);
                    }
                    let edit = json!({"range":place["range"],"newText":params["newName"]});
                    rows.as_array_mut().unwrap().push(edit);
                }
                json!({"changes":changes})
            }
            "textDocument/definition" => {
                let (uri, at) = (&params["textDocument"]["uri"], &params["position"]);
                if line_at(uri, &at["line"]).ends_with("# other") {
                    json!({"uri":uri,"range":{"start":at,"end":at}})
                } else {
                    json!(hits().into_iter().find(|v| {
                        let line = line_at(&v["uri"], &v["range"]["start"]["line"]);
                        line.trim_start().starts_with("def ")
                    }))
                }
            }
            "textDocument/diagnostic" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap();
                json!({"kind":"full","items":problems(&files, uri)})
            }
            _ => Value::Null,
        };
        if message.get("id").is_some() && !method.is_empty() {
            let reply = json!({"jsonrpc":"2.0","id":message["id"],"result":result}).to_string();
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "Content-Length: {}\r\n\r\n{reply}", reply.len());
            let _ = out.flush();
        }
    }
}

// ---- Repositories and commands ----

struct Repo {
    dir: PathBuf,
    root: PathBuf,
    mode: &'static str,
}

struct Output {
    code: i32,
    out: String,
    err: String,
}

const FILES: &[(&str, &str)] = &[
    (
        "lib/heap.py",
        "class Heap:\n    def push(self, x):\n        return x\n\n    def drop(self):\n        self.push(1)\n\n\ndef make(a, b):\n    return Heap()\n",
    ),
    (
        "app.py",
        "from lib.heap import make\n\n\ndef run():\n    h = make(1, 2)\n    é = 'é😀'; h.push(é)\n    stack.push(3)  # other\n    # push it again\n",
    ),
    (
        "test_app.py",
        "from lib.heap import make\n\n\ndef test_run():\n    make(3, 4).push(5)\n",
    ),
];

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("st-test-{}-{n}", std::process::id()));
        let root = dir.join("repo");
        fs::create_dir_all(&root).unwrap();
        let repo = Self {
            dir,
            root,
            mode: "",
        };
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.git(&["init", "-q"]);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "x"]);
        let exe = env::current_exe().unwrap();
        let config = json!({"servers":{"mock":{"command":[exe, "--server"],
            "languages":{"py":"python"}}}});
        fs::write(repo.dir.join("config.json"), config.to_string()).unwrap();
        repo
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.root)
            .status();
        assert!(status.unwrap().success());
    }

    fn run(&self, cwd: &str, args: &[&str], input: &str, extra: &[(&str, &str)]) -> Output {
        let binary = env::var_os("ST_TEST_BINARY");
        let binary = binary.unwrap_or_else(|| env!("CARGO_BIN_EXE_st").into());
        let mut child = Command::new(binary)
            .args(args)
            .current_dir(self.root.join(cwd))
            .env("ST_CONFIG", self.dir.join("config.json"))
            .env("ST_IDLE", "20")
            .env("MOCK", self.mode)
            .envs(extra.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that does not read its input may already have finished.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let output = child.wait_with_output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace('\\', "/");
        Output {
            code: output.status.code().unwrap(),
            out: text(output.stdout),
            err: text(output.stderr),
        }
    }

    fn st(&self, args: &[&str]) -> Output {
        self.run("", args, "", &[])
    }

    /// Run and require success.
    fn ok(&self, args: &[&str]) -> Output {
        let output = self.st(args);
        assert_eq!(output.code, 0, "{args:?}: {}{}", output.out, output.err);
        output
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        self.st(&["stop"]);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[track_caller]
fn has(text: &str, part: &str) {
    assert!(text.contains(part), "expected {part:?} in:\n{text}");
}

#[track_caller]
fn lines(text: &str, n: usize) {
    assert_eq!(text.lines().count(), n, "{text}");
}

// ---- Scenarios ----

fn def_and_show() {
    let r = Repo::new(FILES);
    let one = r.ok(&["def", "Heap.push"]);
    assert_eq!(one.out, "lib/heap.py:2:9:    def push(self, x):\n");
    lines(&r.ok(&["def", "Heap.*"]).out, 2);
    let here = r.run("lib", &["def", "make"], "", &[]);
    assert_eq!(here.out, "heap.py:9:5:def make(a, b):\n");
    let miss = r.st(&["def", "make", "absent"]);
    assert_eq!(miss.code, 1);
    has(&miss.out, "lib/heap.py:9:5:");
    has(&miss.err, "no declaration of absent");
    assert_eq!(r.st(&["def", "run", "--within", "lib"]).code, 1);
    let show = r.ok(&["show", "Heap.push", "make"]).out;
    has(
        &show,
        "lib/heap.py:2-3 Heap.push\n    def push(self, x):\n        return x\n",
    );
    has(&show, "used 3:\n");
    has(&show, "    6 in Heap.drop: self.push(1)");
    has(&show, "    6 in run: é = 'é😀'; h.push(é)");
    has(
        &show,
        "tests 1:\n  test_app.py\n    5 in test_run: make(3, 4).push(5)",
    );
    assert!(
        !show.contains("push it again") && !show.contains("import make"),
        "{show}"
    );
    let calls = r.ok(&["show", "app.py:4"]).out;
    has(&calls, "it uses:\n  lib/heap.py:9-10\ndef make(a, b):");
    lines(&r.ok(&["show", "Heap.drop", "-s"]).out, 3);
    has(&r.ok(&["show", "-n", "Heap.push"]).out, "\n2\t    def push");
    let outline = r.ok(&["show", "lib/heap.py"]).out;
    has(&outline, "1-6\tclass Heap:\n2-3\t  def push(self, x):");
    assert_ne!(r.st(&["show", "absent"]).code, 0);
}

fn find_by_keywords() {
    let r = Repo::new(FILES);
    r.write(
        "net/upload.py",
        "class Client:\n    # Tries again when the server is slow.\n    def send_with_retries(self, part):\n        return part\n\n\ndef noise():\n    retry = 1\n    return retry\n",
    );
    let found = r
        .ok(&["find", "retrying", "a", "send", "to", "the", "server"])
        .out;
    let best =
        "net/upload.py:3-4 def send_with_retries(self, part):\nnet/upload.py:7-9 def noise():\n";
    let names = "net/upload.py: Client.send_with_retries 3-4, noise 7-9\n";
    assert!(found.starts_with(names), "{found}");
    has(
        &found,
        "net/upload.py:3-4 Client.send_with_retries\n    def send",
    );
    has(&found, "net/upload.py:7-9 noise\ndef noise():\n");
    let short = r.ok(&["find", "-l", "retry", "send"]).out;
    assert_eq!(short, best);
    // A whole identifier outweighs its words.
    let exact = r.ok(&["find", "-l", "send_with_retries", "retry"]).out;
    assert!(exact.starts_with(best), "{exact}");
    r.write(
        "names.py",
        "def makeBigList():\n    pass\n\n\ndef make_big_list():\n    pass\n",
    );
    let long = r.ok(&["find", "-l", "make_big_list", "make_big"]).out;
    assert!(long.starts_with("names.py:5-6 "), "{long}");
    assert_eq!(r.st(&["find", "zebra"]).code, 1);
    assert_eq!(r.st(&["find", "retry", "--within", "lib"]).code, 1);
    // --root searches a directory on its own, whatever Git makes of it.
    let inner = r.ok(&["--root", "net", "find", "-l", "push", "retry"]).out;
    lines(&inner, 2);
    assert!(!inner.contains("heap"), "{inner}");
    // A file name in front of a function works like a module name.
    has(
        &r.ok(&["show", "upload.noise"]).out,
        "net/upload.py:7-9 noise",
    );
}

fn refs_and_pipes() {
    let r = Repo::new(FILES);
    let refs = r.ok(&["refs", "Heap.push"]);
    lines(&refs.out, 3);
    has(&refs.out, "lib/heap.py:6:14:        self.push(1)");
    has(&refs.out, "test_app.py:5:16:");
    // Columns are bytes, whatever the server counts in.
    let row = r.text("app.py").lines().nth(5).unwrap().to_owned();
    let column = row.find("push").unwrap() + 1;
    has(&refs.out, &format!("app.py:6:{column}:"));
    has(&refs.err, "3 uses in 3 files");
    has(&refs.err, "Nothing left to check by hand");
    let short = r.ok(&["refs", "Heap.push", "-l"]).out;
    assert_eq!(short, "app.py:6\nlib/heap.py:6\ntest_app.py:5\n");
    lines(&r.ok(&["refs", "Heap.push", "--no-tests"]).out, 2);
    lines(&r.ok(&["refs", "Heap.push", "--within", "lib"]).out, 1);
    let found = r.ok(&["def", "Heap.push"]).out;
    let piped = r.run("", &["refs", "-"], &found, &[]);
    assert_eq!(piped.out, refs.out, "{}", piped.err);
    has(&r.ok(&["refs", "Heap.push", "make"]).out, "make\t");
    let bad = r.st(&["refs", "absent"]);
    assert!(bad.code != 0 && bad.out.is_empty());
}

fn names_in_strings() {
    let r = Repo::new(FILES);
    r.write(
        "lib/other.py",
        "class Stack:\n    def push(self, x):  # other\n        pass\n",
    );
    let text = "patch('lib.other.Stack.push')  # other\npatch('lib.heap.Heap.push')  # other\npatch('lib.heap.Sub.push')  # other\n";
    r.write("test_more.py", text);
    let err = r.ok(&["refs", "Heap.push"]).err;
    has(&err, "2 to check by hand");
    has(&err, "test_more.py:2 [named in a string]");
    has(&err, "test_more.py:3 [named in a string]");
    // Scripts can tell a finished job from one with places left.
    assert_eq!(r.st(&["refs", "--strict", "Heap.push"]).code, 3);
    let done = r.st(&["rename", "--strict", "Heap.push=add"]);
    assert_eq!(done.code, 3, "{}{}", done.out, done.err);
    has(&r.text("lib/heap.py"), "def add(self, x)");
    r.write("test_more.py", "");
    r.ok(&["refs", "--strict", "Heap.add"]);
}

fn outside_edits() {
    let r = Repo::new(FILES);
    lines(&r.ok(&["refs", "Heap.push"]).out, 3);
    r.write("more.py", "from lib.heap import make\nmake(1, 2).push(9)\n");
    has(&r.ok(&["refs", "Heap.push"]).out, "more.py:2:12:");
    fs::remove_file(r.root.join("more.py")).unwrap();
    r.write("app.py", &format!("\n\n{}", r.text("app.py")));
    let rows = r.ok(&["refs", "Heap.push"]).out;
    assert!(!rows.contains("more.py"), "{rows}");
    has(&rows, "app.py:8:");
}

fn callers() {
    let r = Repo::new(FILES);
    let rows = r.ok(&["callers", "Heap.push"]).out;
    for name in ["drop", "run", "test_run"] {
        has(&rows, name);
    }
    r.write(
        "top.py",
        "from app import run\n\n\ndef outer():\n    run()\n",
    );
    has(
        &r.ok(&["callers", "Heap.push", "--depth", "2"]).out,
        "outer",
    );
}

fn rename_many() {
    let r = Repo::new(FILES);
    let before = r.text("app.py");
    let dry = r.ok(&["rename", "Heap.push=add", "make=build", "--dry-run"]);
    assert_eq!(r.text("app.py"), before);
    has(&dry.out, "app.py");
    let done = r.ok(&["rename", "Heap.push=add", "make=build", "--no-comments"]);
    has(&(done.out + &done.err), "Nothing left to check by hand");
    let app = r.text("app.py");
    has(&app, "import build");
    has(&app, "h = build(1, 2)");
    has(&app, "é = 'é😀'; h.add(é)");
    has(&app, "stack.push(3)  # other");
    has(&app, "# push it again");
    has(&r.text("lib/heap.py"), "def add(self, x):");
    has(&r.text("lib/heap.py"), "self.add(1)");
    has(&r.text("test_app.py"), "build(3, 4).add(5)");
    // The server sees the new names at once.
    lines(&r.ok(&["refs", "Heap.add"]).out, 3);
}

fn rename_is_all_or_nothing() {
    let r = Repo::new(FILES);
    let texts = || FILES.iter().map(|(p, _)| r.text(p)).collect::<Vec<_>>();
    let before = texts();
    let one = r.st(&["rename", "Heap.push=add", "absent=x"]);
    assert_ne!(one.code, 0);
    has(&one.err, "absent");
    let odd = r.st(&["rename", "Heap.push=not valid"]);
    assert_ne!(odd.code, 0);
    assert_eq!(texts(), before);
}

fn ambiguous_names() {
    let twice = [
        ("a.py", "class A:\n    def go(self):\n        pass\n"),
        ("b.py", "class B:\n    def go(self):\n        pass\n"),
    ];
    let r = Repo::new(&twice);
    let refs = r.st(&["refs", "go"]);
    assert_ne!(refs.code, 0);
    has(&refs.err, "a.py:2:9");
    has(&refs.err, "b.py:2:9");
    assert_ne!(r.st(&["rename", "go=run"]).code, 0);
    assert_eq!(r.text("a.py"), twice[0].1);
    r.ok(&["refs", "A.go"]);
}

fn check_finds_broken_callers() {
    let r = Repo::new(FILES);
    has(&r.st(&["check"]).err, "no changed source files");
    let edited = r.text("lib/heap.py").replace("make(a, b)", "make(a)");
    r.write("lib/heap.py", &edited);
    let check = r.st(&["check"]);
    assert_eq!(check.code, 1, "{}{}", check.out, check.err);
    has(&check.out, "app.py:5:9: error: make takes 1");
    has(&check.out, "test_app.py:5:5: error: make takes 1");
    for path in ["app.py", "test_app.py"] {
        let text = r.text(path).replace("(1, 2)", "(1)");
        r.write(path, &text.replace("(3, 4)", "(3)"));
    }
    lines(&r.ok(&["check"]).out, 0);
}

fn server_failures() {
    let mut r = Repo::new(FILES);
    r.mode = "broken";
    let refs = r.st(&["refs", "Heap.push"]);
    assert_ne!(refs.code, 0);
    lines(&refs.out, 0);
    has(&refs.err, "needs Node 99");
    // def needs no server.
    r.ok(&["def", "Heap.push"]);
}

fn slow_server() {
    let mut r = Repo::new(FILES);
    r.mode = "slow";
    let short = [("ST_TIMEOUT", "1")];
    let early = r.run("", &["refs", "Heap.push"], "", &short);
    assert_ne!(early.code, 0);
    has(&early.err, "not ready yet");
    lines(&r.ok(&["refs", "Heap.push"]).out, 3);
}

#[cfg(unix)]
fn servers_inside_the_repository() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new(FILES);
    for name in [
        "basedpyright-langserver",
        "pyright-langserver",
        "ty",
        "pylsp",
    ] {
        let path = format!("bin/{name}");
        r.write(&path, "#!/bin/sh\ntouch \"$(dirname \"$0\")/ran\"\n");
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(r.root.join(path), mode).unwrap();
    }
    // A link to the repository must not help either.
    let link = r.dir.join("link");
    std::os::unix::fs::symlink(&r.root, &link).unwrap();
    let path = format!(
        "{0}/bin:{1}/bin:/usr/bin:/bin",
        r.root.display(),
        link.display()
    );
    let extra = [
        ("PATH", path.as_str()),
        ("ST_CONFIG", "/nonexistent"),
        ("ST_ONLY_PATH", "1"),
    ];
    let refs = r.run("", &["refs", "Heap.push"], "", &extra);
    assert_ne!(refs.code, 0);
    assert!(!r.root.join("bin/ran").exists());
}

#[cfg(not(unix))]
fn servers_inside_the_repository() {}

fn background_process() {
    let r = Repo::new(FILES);
    r.ok(&["def", "Heap.push"]);
    let none = r.st(&["status"]);
    has(&(none.out + &none.err), "no background process");
    r.ok(&["refs", "Heap.push"]);
    has(&r.ok(&["status"]).out, "mock");
    r.ok(&["stop"]);
    lines(&r.ok(&["refs", "Heap.push"]).out, 3);
}
