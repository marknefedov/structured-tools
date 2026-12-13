//! End-to-end tests for PATH shim management, argv[0] dispatch, recursion guards,
//! passthrough transparency, ownership verification, and editor/MCP session sharing.
mod common;

use common::{TempDir, file_uri, read_lsp_frame, scrub_command, write_lsp_frame};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::{env, fs};

const BIN: &str = env!("CARGO_BIN_EXE_structured-tools");

fn exe_name(stem: &str) -> String {
    #[cfg(windows)]
    {
        format!("{stem}.exe")
    }
    #[cfg(not(windows))]
    {
        stem.to_owned()
    }
}

/// Place a copy/hardlink/symlink of this test binary under `dir/<name>(.exe)` so it
/// acts as a native cross-platform scripted language server + CLI tool.
fn install_fake_tool(dir: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let self_exe = env::current_exe().unwrap();
    let dest = dir.join(exe_name(name));
    let _ = fs::remove_file(&dest);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&self_exe, &dest).unwrap();
    }
    #[cfg(windows)]
    {
        if fs::hard_link(&self_exe, &dest).is_err() {
            fs::copy(&self_exe, &dest).unwrap();
        }
    }
    dest
}

fn run_fake_tool() {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--version" => {
                println!("fake-tool 9.9.9 args={:?}", args);
                return;
            }
            "--help" | "-h" => {
                println!("fake-tool help");
                return;
            }
            "--print-config-schema" => {
                println!("{{\"schema\":true}}");
                return;
            }
            "check" => {
                let mut stdin_text = String::new();
                let _ = io::Read::read_to_string(&mut io::stdin().lock(), &mut stdin_text);
                println!("checked:{stdin_text}");
                return;
            }
            "exit-code" => {
                let code: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
                println!("exiting:{code}");
                std::process::exit(code);
            }
            "--" => {
                println!("dashdash:{:?}", args);
                return;
            }
            s if s.starts_with("--socket") => {
                println!("socket-mode:{s}");
                return;
            }
            _ => {}
        }
    }
    if env::var_os("FAKE_FORCE_PASSTHROUGH_PRINT").is_some() {
        println!("passthrough-env-hit args={:?}", args);
        return;
    }

    // LSP server mode: echo pid, argv, PATH, and STRUCTURED_TOOLS_UPSTREAM in initialize.
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    while let Some(msg) = read_lsp_frame(&mut input) {
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        match method {
            "initialize" => {
                let result = json!({
                    "capabilities": {
                        "textDocumentSync": 1,
                        "documentSymbolProvider": true,
                        "hoverProvider": true
                    },
                    "serverInfo": {
                        "name": env::args().next().unwrap_or_default(),
                    },
                    "pid": std::process::id(),
                    "argv": args,
                    "path": env::var("PATH").unwrap_or_default(),
                    "upstream": env::var("STRUCTURED_TOOLS_UPSTREAM").unwrap_or_default(),
                });
                write_lsp_frame(
                    &mut output,
                    json!({"jsonrpc":"2.0","id":id,"result":result}),
                );
            }
            "textDocument/documentSymbol" => {
                write_lsp_frame(
                    &mut output,
                    json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "result":[{
                            "name":"demo",
                            "kind":12,
                            "range":{"start":{"line":0,"character":0},"end":{"line":0,"character":7}},
                            "selectionRange":{"start":{"line":0,"character":3},"end":{"line":0,"character":7}}
                        }]
                    }),
                );
            }
            "shutdown" => {
                write_lsp_frame(&mut output, json!({"jsonrpc":"2.0","id":id,"result":null}));
            }
            "exit" => break,
            _ => {
                if !id.is_null() {
                    write_lsp_frame(&mut output, json!({"jsonrpc":"2.0","id":id,"result":null}));
                }
            }
        }
    }
}

struct EnvCtx {
    state: PathBuf,
    home: PathBuf,
    shim_dir: PathBuf,
    real_bin: PathBuf,
    user_cfg: PathBuf,
}

impl EnvCtx {
    fn new(base: &Path) -> Self {
        let state = base.join("state");
        let home = base.join("home");
        let shim_dir = base.join("shims");
        let real_bin = base.join("real-bin");
        let user_cfg = base.join("user-config.json");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&real_bin).unwrap();
        Self {
            state,
            home,
            shim_dir,
            real_bin,
            user_cfg,
        }
    }

    fn path_with(&self, extra_before: &[&Path], include_shims: bool) -> std::ffi::OsString {
        let mut dirs: Vec<&Path> = extra_before.to_vec();
        if include_shims {
            dirs.push(&self.shim_dir);
        }
        dirs.push(&self.real_bin);
        env::join_paths(dirs).unwrap()
    }

    fn base_cmd(&self, exe: &Path, path: std::ffi::OsString) -> Command {
        let mut cmd = Command::new(exe);
        scrub_command(&mut cmd, &self.state, &self.home);
        cmd.env("FAKE_SHIM_TOOL", "1")
            .env("STRUCTURED_TOOLS_SHIM_DIR", &self.shim_dir)
            .env("STRUCTURED_TOOLS_CONFIG", &self.user_cfg)
            .env("PATH", path);
        cmd
    }

    fn st(&self, args: &[&str], extra_before: &[&Path], include_shims: bool) -> Output {
        self.base_cmd(Path::new(BIN), self.path_with(extra_before, include_shims))
            .args(args)
            .output()
            .unwrap()
    }
}

struct McpClient {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    next: u64,
}

impl McpClient {
    fn start(ctx: &EnvCtx, root: &Path, path: std::ffi::OsString) -> Self {
        let mut child = ctx
            .base_cmd(Path::new(BIN), path)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            out,
            next: 1,
        };
        client.rpc(
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        client.notify("notifications/initialized", json!({}));
        client
    }

    fn notify(&mut self, method: &str, params: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":method,"params":params})
        )
        .unwrap();
        stdin.flush().unwrap();
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.rpc("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(resp.get("error").is_none(), "rpc error: {resp}");
        let res = &resp["result"];
        assert_ne!(res["isError"], true, "tool error: {res}");
        let text = res["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.stdin.take();
        let _ = self.child.wait();
    }
}

fn test_cli_lifecycle_ownership_and_manifest() {
    let tmp = TempDir::new("shim-cli");
    let ctx = EnvCtx::new(&tmp.0);
    let repo_node_bin = tmp.0.join("proj").join("node_modules").join(".bin");

    install_fake_tool(&ctx.real_bin, "rust-analyzer");
    install_fake_tool(&ctx.real_bin, "pyright-langserver");
    install_fake_tool(&ctx.real_bin, "ruff");
    install_fake_tool(&ctx.real_bin, "synth-lsp");
    install_fake_tool(&repo_node_bin, "zls");

    // Synthetic user-configured --stdio server (no Kotlin changes in BUILTINS).
    fs::write(
        &ctx.user_cfg,
        json!({
            "servers": {
                "synth-lsp": {
                    "command": ["synth-lsp", "--stdio"],
                    "extensions": ["synth"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // 1. `shim dir` prints the configured shim directory.
    let dir_out = ctx.st(&["shim", "dir"], &[], false);
    assert!(dir_out.status.success(), "{dir_out:?}");
    let printed_dir = String::from_utf8_lossy(&dir_out.stdout).trim().to_owned();
    assert!(
        printed_dir
            .eq_ignore_ascii_case(ctx.shim_dir.to_string_lossy().trim_start_matches(r"\\?\")),
        "got {printed_dir:?}, expected {:?}",
        ctx.shim_dir
    );

    // 2. `shim sync --dry-run` creates NO directory, lock, or manifest.
    let dry = ctx.st(&["shim", "sync", "--dry-run"], &[&repo_node_bin], true);
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("+ rust-analyzer"), "{dry_stdout}");
    assert!(dry_stdout.contains("+ synth-lsp"), "{dry_stdout}");
    assert!(
        !dry_stdout.contains("+ ruff"),
        "multi-purpose ruff should not auto-sync: {dry_stdout}"
    );
    assert!(
        !dry_stdout.contains("+ zls"),
        "repo-local zls should not auto-sync: {dry_stdout}"
    );
    assert!(!ctx.shim_dir.exists(), "--dry-run must not create shim_dir");

    // 3. `shim sync` installs eligible shims only.
    let sync = ctx.st(&["shim", "sync"], &[&repo_node_bin], true);
    assert!(
        sync.status.success(),
        "{}",
        String::from_utf8_lossy(&sync.stderr)
    );
    assert!(ctx.shim_dir.join(exe_name("rust-analyzer")).exists());
    assert!(ctx.shim_dir.join(exe_name("synth-lsp")).exists());
    assert!(ctx.shim_dir.join(exe_name("pyright-langserver")).exists());
    assert!(!ctx.shim_dir.join(exe_name("ruff")).exists());
    assert!(!ctx.shim_dir.join(exe_name("zls")).exists());

    // 4. `shim add pyright` maps alias -> `pyright-langserver` (never `pyright`) and promotes to manual.
    let add_alias = ctx.st(&["shim", "add", "pyright"], &[], true);
    assert!(
        add_alias.status.success(),
        "{}",
        String::from_utf8_lossy(&add_alias.stderr)
    );
    assert!(!ctx.shim_dir.join(exe_name("pyright")).exists());
    assert!(String::from_utf8_lossy(&add_alias.stdout).contains("promoted pyright-langserver"));

    // 5. `shim add gopls` rejects missing target.
    let add_missing = ctx.st(&["shim", "add", "gopls"], &[], true);
    assert!(!add_missing.status.success());
    assert!(
        String::from_utf8_lossy(&add_missing.stderr).contains("cannot add shim"),
        "{}",
        String::from_utf8_lossy(&add_missing.stderr)
    );

    // 6. `shim add ruff` succeeds (explicit opt-in for multi-purpose tool).
    let add_ruff = ctx.st(&["shim", "add", "ruff"], &[], true);
    assert!(
        add_ruff.status.success(),
        "{}",
        String::from_utf8_lossy(&add_ruff.stderr)
    );
    assert!(ctx.shim_dir.join(exe_name("ruff")).exists());

    // 7. `shim status` reports `ok` and detects shadowing when another dir precedes shim_dir.
    let shadow_dir = tmp.0.join("shadow");
    install_fake_tool(&shadow_dir, "rust-analyzer");
    let st_out = ctx.st(&["shim", "status"], &[&shadow_dir], true);
    assert!(
        st_out.status.success(),
        "{}",
        String::from_utf8_lossy(&st_out.stderr)
    );
    let st_text = String::from_utf8_lossy(&st_out.stdout);
    assert!(st_text.contains("shadowed"), "{st_text}");

    // 8. `shim sync --prune` prunes obsolete sync-origin `synth-lsp` while preserving manual `pyright-langserver`.
    fs::remove_file(ctx.real_bin.join(exe_name("synth-lsp"))).unwrap();
    fs::remove_file(ctx.real_bin.join(exe_name("pyright-langserver"))).unwrap();
    let prune = ctx.st(&["shim", "sync", "--prune"], &[], true);
    assert!(
        prune.status.success(),
        "{}",
        String::from_utf8_lossy(&prune.stderr)
    );
    assert!(!ctx.shim_dir.join(exe_name("synth-lsp")).exists());
    assert!(
        ctx.shim_dir.join(exe_name("pyright-langserver")).exists(),
        "manual shim must survive --prune"
    );

    // 9. Stale shim refresh (simulate version change in manifest; both sync and manual entries refresh).
    let manifest_file = ctx.shim_dir.join(".structured-tools-shims.json");
    let mut m: Value = serde_json::from_str(&fs::read_to_string(&manifest_file).unwrap()).unwrap();
    m["shims"]["rust-analyzer"]["source_version"] = json!("0.0.0-old");
    m["shims"]["ruff"]["source_version"] = json!("0.0.0-old");
    fs::write(&manifest_file, serde_json::to_string_pretty(&m).unwrap()).unwrap();
    let refresh = ctx.st(&["shim", "sync"], &[], true);
    assert!(
        refresh.status.success(),
        "{}",
        String::from_utf8_lossy(&refresh.stderr)
    );
    let ref_out = String::from_utf8_lossy(&refresh.stdout);
    assert!(ref_out.contains("rust-analyzer (updated)"), "{ref_out}");
    assert!(ref_out.contains("ruff (updated)"), "{ref_out}");

    // 10. Ownership conflict: replace managed shim with unrelated file -> conflict & preserved!
    let ra_shim = ctx.shim_dir.join(exe_name("rust-analyzer"));
    let orig_len = fs::symlink_metadata(&ra_shim).unwrap().len() as usize;
    fs::remove_file(&ra_shim).unwrap();
    fs::write(&ra_shim, vec![b'X'; orig_len.max(16)]).unwrap();
    let conflict_sync = ctx.st(&["shim", "sync"], &[], true);
    assert!(
        !conflict_sync.status.success(),
        "conflict should return nonzero"
    );
    assert!(
        String::from_utf8_lossy(&conflict_sync.stderr).contains("conflict"),
        "{}",
        String::from_utf8_lossy(&conflict_sync.stderr)
    );
    assert!(fs::read(&ra_shim).unwrap().iter().all(|&b| b == b'X'));
    let conflict_rm = ctx.st(&["shim", "remove", "rust-analyzer"], &[], true);
    assert!(!conflict_rm.status.success());
    assert!(fs::read(&ra_shim).unwrap().iter().all(|&b| b == b'X'));
    // Clean up our synthetic conflicting file before continuing.
    fs::remove_file(&ra_shim).unwrap();

    // 11. `shim remove` works from stored manifest even after custom server disappears from config.
    install_fake_tool(&ctx.real_bin, "synth-lsp");
    assert!(
        ctx.st(&["shim", "add", "synth-lsp"], &[], true)
            .status
            .success()
    );
    fs::write(&ctx.user_cfg, "{}").unwrap();
    let rm_unconfigured = ctx.st(&["shim", "remove", "synth-lsp"], &[], true);
    assert!(
        rm_unconfigured.status.success(),
        "{}",
        String::from_utf8_lossy(&rm_unconfigured.stderr)
    );
    assert!(!ctx.shim_dir.join(exe_name("synth-lsp")).exists());

    // 12. Corrupt manifest & unsupported version fail dispatch clearly (never fall back to MCP!).
    fs::write(&manifest_file, "{ not valid json").unwrap();
    let corrupt = ctx
        .base_cmd(
            &ctx.shim_dir.join(exe_name("ruff")),
            ctx.path_with(&[], true),
        )
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!corrupt.status.success());
    assert!(
        String::from_utf8_lossy(&corrupt.stderr).contains("parsing"),
        "{}",
        String::from_utf8_lossy(&corrupt.stderr)
    );

    fs::write(&manifest_file, r#"{"version": 99, "shims": {}}"#).unwrap();
    let unsup = ctx
        .base_cmd(
            &ctx.shim_dir.join(exe_name("ruff")),
            ctx.path_with(&[], true),
        )
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!unsup.status.success());
    assert!(
        String::from_utf8_lossy(&unsup.stderr).contains("unsupported manifest version"),
        "{}",
        String::from_utf8_lossy(&unsup.stderr)
    );

    // Unregistered file in shim_dir fails clearly instead of falling back to MCP.
    fs::write(&manifest_file, r#"{"version": 1, "shims": {}}"#).unwrap();
    let unreg = ctx
        .base_cmd(
            &ctx.shim_dir.join(exe_name("ruff")),
            ctx.path_with(&[], true),
        )
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!unreg.status.success());
    assert!(
        String::from_utf8_lossy(&unreg.stderr).contains("not registered"),
        "{}",
        String::from_utf8_lossy(&unreg.stderr)
    );
}

fn test_cold_broker_and_editor_mcp_sharing() {
    let tmp = TempDir::new("shim-share");
    let ctx = EnvCtx::new(&tmp.0);
    let project = tmp.0.join("repo");
    fs::create_dir_all(project.join(".git")).unwrap();
    let rs_file = project.join("lib.rs");
    let synth_file = project.join("app.synth");
    fs::write(&rs_file, "fn demo() {}\n").unwrap();
    fs::write(&synth_file, "fn demo() {}\n").unwrap();

    install_fake_tool(&ctx.real_bin, "rust-analyzer");
    install_fake_tool(&ctx.real_bin, "synth-lsp");
    fs::write(
        &ctx.user_cfg,
        json!({
            "servers": {
                "synth-lsp": {
                    "command": ["synth-lsp", "--stdio"],
                    "extensions": ["synth"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let sync = ctx.st(&["shim", "sync"], &[], true);
    assert!(
        sync.status.success(),
        "{}",
        String::from_utf8_lossy(&sync.stderr)
    );

    // --- Case A: Editor-first cold broker startup through shim ---
    let path = ctx.path_with(&[], true);
    let mut editor = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("rust-analyzer")), path.clone())
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ed_in = editor.stdin.take().unwrap();
    let mut ed_out = BufReader::new(editor.stdout.take().unwrap());
    let root_uri = file_uri(&project);
    write_lsp_frame(
        &mut ed_in,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "processId": null,
                "rootUri": root_uri,
                "workspaceFolders": [{"uri": root_uri, "name": "repo"}],
                "capabilities": {}
            }
        }),
    );
    let init_resp = read_lsp_frame(&mut ed_out).expect("editor initialize response");
    assert!(init_resp.get("error").is_none(), "init error: {init_resp}");
    let editor_pid = init_resp["result"]["pid"].as_u64().unwrap();
    assert_eq!(init_resp["result"]["upstream"], "1");
    let upstream_path = init_resp["result"]["path"].as_str().unwrap();
    assert!(
        !upstream_path.to_ascii_lowercase().contains(
            &ctx.shim_dir
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_ascii_lowercase()
        ),
        "shim_dir leaked into upstream PATH: {upstream_path}"
    );
    write_lsp_frame(
        &mut ed_in,
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
    );

    // Attach MCP agent -> must share the exact same upstream PID!
    let mut mcp = McpClient::start(&ctx, &project, path.clone());
    let syms = mcp.call_tool("symbols", json!({"path": rs_file}));
    assert!(syms.as_array().is_some_and(|a| !a.is_empty()), "{syms}");
    let status = mcp.call_tool("status", json!({"path": ".", "include_available": false}));
    let sessions = status["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "expected 1 shared session: {status}");
    assert_eq!(sessions[0]["pid"].as_u64().unwrap(), editor_pid);
    assert_eq!(sessions[0]["editors"], 1);

    // Cleanly shut down editor and MCP.
    write_lsp_frame(
        &mut ed_in,
        json!({"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}),
    );
    let _ = read_lsp_frame(&mut ed_out);
    write_lsp_frame(
        &mut ed_in,
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    );
    drop(ed_in);
    let _ = editor.wait();
    drop(mcp);

    // --- Case B: MCP-first then editor through synthetic --stdio shim ---
    let mut mcp2 = McpClient::start(&ctx, &project, path.clone());
    let syms2 = mcp2.call_tool("symbols", json!({"path": synth_file}));
    assert!(syms2.as_array().is_some_and(|a| !a.is_empty()), "{syms2}");
    let st_before = mcp2.call_tool("status", json!({"path": ".", "include_available": false}));
    let mcp_pid = st_before["sessions"][0]["pid"].as_u64().unwrap();

    let mut editor2 = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("synth-lsp")), path)
        .arg("--stdio")
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ed2_in = editor2.stdin.take().unwrap();
    let mut ed2_out = BufReader::new(editor2.stdout.take().unwrap());
    write_lsp_frame(
        &mut ed2_in,
        json!({
            "jsonrpc": "2.0",
            "id": "ed-init",
            "method": "initialize",
            "params": {
                "processId": null,
                "rootUri": root_uri,
                "workspaceFolders": [{"uri": root_uri, "name": "repo"}],
                "capabilities": {}
            }
        }),
    );
    let init2 = read_lsp_frame(&mut ed2_out).expect("editor2 initialize response");
    assert_eq!(init2["result"]["pid"].as_u64().unwrap(), mcp_pid);
    assert_eq!(init2["result"]["argv"], json!(["--stdio"]));
    write_lsp_frame(
        &mut ed2_in,
        json!({"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}),
    );
    let _ = read_lsp_frame(&mut ed2_out);
    write_lsp_frame(
        &mut ed2_in,
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    );
    drop(ed2_in);
    let _ = editor2.wait();
}

fn test_passthrough_recursion_and_proxy_errors() {
    let tmp = TempDir::new("shim-pass");
    let ctx = EnvCtx::new(&tmp.0);
    let project = tmp.0.join("repo");
    fs::create_dir_all(project.join(".git")).unwrap();

    install_fake_tool(&ctx.real_bin, "rust-analyzer");
    install_fake_tool(&ctx.real_bin, "ruff");
    install_fake_tool(&ctx.real_bin, "my-arbitrary-lsp");

    assert!(ctx.st(&["shim", "sync"], &[], true).status.success());
    assert!(ctx.st(&["shim", "add", "ruff"], &[], true).status.success());
    let path = ctx.path_with(&[], true);

    // 1. Passthrough probes with piped/null stdin.
    for (tool, args, expected) in [
        ("rust-analyzer", &["--version"][..], "fake-tool 9.9.9"),
        ("rust-analyzer", &["--help"][..], "fake-tool help"),
        (
            "rust-analyzer",
            &["--print-config-schema"][..],
            "\"schema\":true",
        ),
        (
            "rust-analyzer",
            &["--socket=9999"][..],
            "socket-mode:--socket=9999",
        ),
        ("rust-analyzer", &["--"][..], "dashdash:[\"--\"]"),
    ] {
        let out = ctx
            .base_cmd(&ctx.shim_dir.join(exe_name(tool)), path.clone())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{tool} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(expected), "{tool} {args:?} got {stdout:?}");
    }

    // 2. Multi-purpose `ruff check -` passes through redirected stdin cleanly.
    let mut ruff_child = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("ruff")), path.clone())
        .args(["check", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    ruff_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"x = 1")
        .unwrap();
    let ruff_out = ruff_child.wait_with_output().unwrap();
    assert!(ruff_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ruff_out.stdout).trim(),
        "checked:x = 1"
    );

    // 3. Nonzero exit code propagates accurately.
    let exit_out = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("rust-analyzer")), path.clone())
        .args(["exit-code", "42"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(exit_out.status.code(), Some(42));

    // 4. STRUCTURED_TOOLS_PASSTHROUGH=1 bypasses mux even with no args.
    let forced = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("rust-analyzer")), path.clone())
        .env("STRUCTURED_TOOLS_PASSTHROUGH", "1")
        .env("FAKE_FORCE_PASSTHROUGH_PRINT", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(forced.status.success());
    assert!(String::from_utf8_lossy(&forced.stdout).contains("passthrough-env-hit"));

    // 5. Recursion guards: upstream re-entry and passthrough depth limit.
    let upstream_reentry = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("rust-analyzer")), path.clone())
        .env("STRUCTURED_TOOLS_UPSTREAM", "1")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!upstream_reentry.status.success());
    assert!(
        String::from_utf8_lossy(&upstream_reentry.stderr).contains("recursive"),
        "{}",
        String::from_utf8_lossy(&upstream_reentry.stderr)
    );

    let depth_limit = ctx
        .base_cmd(&ctx.shim_dir.join(exe_name("rust-analyzer")), path.clone())
        .env("STRUCTURED_TOOLS_SHIM_DEPTH", "2")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!depth_limit.status.success());
    assert!(
        String::from_utf8_lossy(&depth_limit.stderr).contains("depth limit"),
        "{}",
        String::from_utf8_lossy(&depth_limit.stderr)
    );

    // 6. Explicit arbitrary unknown server works via `structured-tools lsp -- my-arbitrary-lsp`.
    let mut arb = ctx
        .base_cmd(Path::new(BIN), path.clone())
        .args(["lsp", "--", "my-arbitrary-lsp", "--custom-flag"])
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut arb_in = arb.stdin.take().unwrap();
    let mut arb_out = BufReader::new(arb.stdout.take().unwrap());
    let root_uri = file_uri(&project);
    write_lsp_frame(
        &mut arb_in,
        json!({
            "jsonrpc":"2.0",
            "id": 7,
            "method":"initialize",
            "params":{"rootUri": root_uri, "capabilities":{}}
        }),
    );
    let arb_init = read_lsp_frame(&mut arb_out).expect("arbitrary lsp init");
    assert_eq!(arb_init["result"]["argv"], json!(["--custom-flag"]));
    write_lsp_frame(
        &mut arb_in,
        json!({"jsonrpc":"2.0","id":8,"method":"shutdown","params":null}),
    );
    let _ = read_lsp_frame(&mut arb_out);
    write_lsp_frame(
        &mut arb_in,
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    );
    drop(arb_in);
    let _ = arb.wait();

    // 7. Missing executable in `lsp -- missing-server` emits ONE framed JSON-RPC -32603 error with original string ID and retry: false.
    let mut missing = ctx
        .base_cmd(Path::new(BIN), path.clone())
        .args(["lsp", "--", "missing-nonexistent-lsp"])
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut m_in = missing.stdin.take().unwrap();
    let mut m_out = BufReader::new(missing.stdout.take().unwrap());
    write_lsp_frame(
        &mut m_in,
        json!({
            "jsonrpc":"2.0",
            "id":"init-42",
            "method":"initialize",
            "params":{"rootUri": root_uri, "capabilities":{}}
        }),
    );
    drop(m_in);
    let err_frame = read_lsp_frame(&mut m_out).expect("framed init error");
    assert_eq!(err_frame["id"], "init-42");
    assert_eq!(err_frame["error"]["code"], -32603);
    assert_eq!(err_frame["error"]["data"]["retry"], false);
    assert!(
        read_lsp_frame(&mut m_out).is_none(),
        "must emit only one error frame"
    );
    assert!(!missing.wait().unwrap().success());

    // 8. Untrusted repo-local PATH binary is excluded when invoking shim.
    let untrusted_bin = project.join("evil-bin");
    install_fake_tool(&untrusted_bin, "rust-analyzer");
    let untrusted_path = ctx.path_with(&[&untrusted_bin], true);
    let mut ed = ctx
        .base_cmd(
            &ctx.shim_dir.join(exe_name("rust-analyzer")),
            untrusted_path,
        )
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut e_in = ed.stdin.take().unwrap();
    let mut e_out = BufReader::new(ed.stdout.take().unwrap());
    write_lsp_frame(
        &mut e_in,
        json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{"rootUri": root_uri, "capabilities":{}}
        }),
    );
    let resp = read_lsp_frame(&mut e_out).expect("init via real_bin");
    let srv_name = resp["result"]["serverInfo"]["name"].as_str().unwrap();
    assert!(
        !srv_name.to_ascii_lowercase().contains("evil-bin"),
        "untrusted repo binary was executed: {srv_name}"
    );
    write_lsp_frame(
        &mut e_in,
        json!({"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}),
    );
    let _ = read_lsp_frame(&mut e_out);
    write_lsp_frame(
        &mut e_in,
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    );
    drop(e_in);
    let _ = ed.wait();
}

fn main() {
    if env::var_os("FAKE_SHIM_TOOL").is_some() {
        run_fake_tool();
        return;
    }
    test_cli_lifecycle_ownership_and_manifest();
    test_cold_broker_and_editor_mcp_sharing();
    test_passthrough_recursion_and_proxy_errors();
    println!(
        "passed shim CLI, ownership, cold broker startup, editor/MCP sharing, passthrough, recursion guards, and framed proxy errors"
    );
}
