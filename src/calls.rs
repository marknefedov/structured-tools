//! Batch caller queries reuse one document outline. Keep the existing
//! single-target response stable for clients that rely on its shape.
use crate::{
    Result,
    lsp::*,
    mux::Pool,
    review, symbols,
    tools::{Reply, Source, items, string},
};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

pub const GUIDE: &str = "Paths absolute or project-relative. Lines one-based. Use shell locally. Batch related methods with read_symbol(name=[...]). For exact uses try references(names,format=usage,audit=true): it explains every other same-spelled match, so only unaccounted entries need a text search. Batch incoming_calls(names), inspect multiple for repeats. Review feedback, run project tests and type checks.";

#[derive(Clone)]
pub struct Options {
    pub batch: bool,
    pub within: Option<PathBuf>,
    exclude_tests: bool,
    summary: bool,
}

impl Options {
    pub fn parse(root: &Path, a: &Value, compact: bool) -> Result<Self> {
        let flag = |k: &str| match a.get(k) {
            None => Ok(false),
            Some(v) => v.as_bool().ok_or_else(|| format!("{k} must be a boolean")),
        };
        let batch = a.get("names").is_some();
        if batch {
            validate(a)?;
        }
        let summary = flag("summary")?;
        ensure!(!summary || batch, "summary requires names");
        let exclude_tests = flag("exclude_tests")?;
        let within = if a.get("within").is_some() {
            let path = Path::new(string(a, "within")?);
            ensure!(
                is_truly_relative(path) && !path.components().any(|c| c == Component::ParentDir),
                "within must be a project-relative directory without '..'"
            );
            let mut relative = PathBuf::new();
            for component in path.components() {
                if let Component::Normal(part) = component {
                    relative.push(part);
                    let meta = root.join(&relative).symlink_metadata()?;
                    ensure!(
                        meta.is_dir() && !meta.is_symlink(),
                        "within must be a directory without symlinks"
                    );
                }
            }
            Some(relative)
        } else {
            None
        };
        ensure!(
            compact || !(batch || within.is_some() || exclude_tests),
            "names and caller filters require compact format"
        );
        Ok(Self {
            batch,
            within,
            exclude_tests,
            summary,
        })
    }

    pub fn accepts(&self, path: &str) -> bool {
        if let Some(prefix) = &self.within
            && (path.contains("://") || !path_starts_with(Path::new(path), prefix))
        {
            return false;
        }
        !self.exclude_tests || !test_path(path)
    }

    pub fn filter(&self, lines: &mut Value) {
        if let Some(map) = lines.as_object_mut() {
            map.retain(|file, _| self.accepts(file));
        }
    }

    pub fn finish(
        &self,
        root: &Path,
        path: &Path,
        data: &mut Value,
        verify: bool,
    ) -> Result<Option<Value>> {
        let rows = data.as_object_mut().ok_or("invalid batch response")?;
        for row in rows.values_mut() {
            if let Some(calls) = row.get_mut("calls") {
                self.filter(calls);
            }
            if let Some(multiple) = row.get_mut("multiple") {
                self.filter(multiple);
                if multiple.as_object().is_some_and(|files| files.is_empty()) {
                    row.as_object_mut().unwrap().remove("multiple");
                }
            }
        }
        let report = if verify {
            review::batch(root, path, rows, self)
        } else {
            None
        };
        if self.summary {
            for row in rows.values_mut() {
                if let Some(files) = row["calls"].as_object() {
                    let count: usize = files.values().map(|lines| items(lines).len()).sum();
                    *row =
                        json!({"declaration":row["declaration"],"lines":count,"files":files.len()});
                }
            }
        }
        Ok(report)
    }
}

pub(crate) fn test_path(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or_default();
    if file.ends_with(".go") {
        return file.ends_with("_test.go") || parts.any(|dir| dir == "testdata");
    }
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    parts.any(|dir| matches!(dir, "test" | "tests" | "__tests__" | "testdata"))
        || file.starts_with("test_")
        || matches!(stem, "test" | "tests")
        || ["_test", "_tests", ".test", ".spec"]
            .iter()
            .any(|suffix| stem.ends_with(suffix))
}

fn validate(a: &Value) -> Result<()> {
    ensure!(
        ["name", "line", "character"]
            .iter()
            .all(|k| a.get(k).is_none()),
        "pass names instead of name or coordinates"
    );
    let names = items(&a["names"]);
    ensure!((1..=32).contains(&names.len()), "expected 1 to 32 names");
    for (i, name) in names.iter().enumerate() {
        ensure!(
            name.as_str().is_some_and(|s| !s.trim().is_empty()),
            "expected nonempty names"
        );
        ensure!(!names[..i].contains(name), "duplicate name {name}");
    }
    Ok(())
}

pub async fn batch(pool: &Pool, source: &Source, a: &Value) -> Reply {
    validate(a)?;
    let mut src = source.clone();
    // Bound the entire batch even if the server stalls on each individual name.
    src.deadline = Some(Instant::now() + crate::mux::request_limit());
    let outline = symbols::rows(&src.outline(pool).await?);
    crate::tools::batch_rows(items(&a["names"]), |name| {
        lookup(pool, &src, &outline, name)
    })
    .await
}

async fn lookup(pool: &Pool, src: &Source, outline: &[Value], name: &str) -> Reply {
    let symbol = symbols::resolve_rows(outline, name, true)?;
    if let Some(uri) = symbol["uri"].as_str() {
        ensure!(uri_key(uri) == src.uri, "symbol belongs to another file");
    }
    let position = symbols::selection(&symbol)?;
    let params = json!({"textDocument":{"uri":src.uri},"position":position});
    let targets = src
        .request(pool, "textDocument/prepareCallHierarchy", params)
        .await?;
    let item = match items(&targets) {
        [one] => one,
        [] => return Err("no call hierarchy target, try referencing_symbols".into()),
        _ => return Err("multiple targets, request full format separately".into()),
    };
    let incoming = src
        .request(pool, "callHierarchy/incomingCalls", json!({"item":item}))
        .await?;
    let (lines, multiple) = symbols::compact_callers(&pool.root, &incoming)?;
    let declaration = position["line"]
        .as_u64()
        .and_then(|n| n.checked_add(1))
        .ok_or("invalid declaration")?;
    let mut row = json!({"declaration":declaration,"calls":lines});
    if multiple.as_object().is_some_and(|files| !files.is_empty()) {
        row["multiple"] = multiple;
    }
    Ok(row)
}

/// The same read-only operation for agents with a shell but no MCP client.
pub fn cli(args: &[std::ffi::OsString]) -> Result<()> {
    let mut args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 argument"));
    let usage = "usage: structured-tools calls FILE NAME... [--within DIR] [--exclude-tests] [--summary] [--no-verify]";
    let path = args.next().ok_or(usage)??;
    if matches!(path, "--help" | "-h") {
        println!(
            "{usage}\n--within takes a directory relative to the current one, like FILE. Inspect results and any review hints. A failed symbol sets a nonzero exit code."
        );
        return Ok(());
    }
    ensure!(!path.starts_with('-'), "{usage}");
    let mut options = json!({"path":path});
    let mut names = Vec::new();
    while let Some(arg) = args.next() {
        match arg? {
            "--within" => options["within"] = json!(args.next().ok_or(usage)??),
            "--exclude-tests" => options["exclude_tests"] = json!(true),
            "--summary" => options["summary"] = json!(true),
            "--no-verify" => options["verify"] = json!(false),
            opt if opt.starts_with('-') => {
                return Err(format!("unknown option {opt}, {usage}").into());
            }
            name => names.push(name),
        }
    }
    ensure!(!names.is_empty(), "{usage}");
    options["names"] = json!(names);
    let mut session = crate::McpSession::cli()?;
    rebase(&session, &mut options)?;
    let params = json!({"name":"incoming_calls","arguments":options});
    let (data, review) = query_session(&mut session, &params)?;
    let errors = data
        .as_object()
        .is_some_and(|rows| rows.values().any(|r| r.get("error").is_some()));
    let mut out = json!({"results":data});
    if let Some(report) = review {
        out["review"] = report;
    }
    crate::write_json(&mut std::io::stdout().lock(), &out)?;
    ensure!(!errors, "one or more lookups failed, see per-name errors");
    Ok(())
}

pub fn refs_cli(args: &[std::ffi::OsString]) -> Result<()> {
    let usage = "usage: structured-tools refs FILE NAME... [--root DIR] [--within DIR] [--exclude-tests] [--audit] [--coverage] [--json | --source | --usage | --usage-source]";
    let mut args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 argument"));
    let path = args.next().ok_or(usage)??;
    if matches!(path, "-h" | "--help") {
        println!(
            "{usage}\nExact references by file and one-based line for 1 to 16 symbols declared in FILE. Names are unique names or Type/method. Several names return a map.\n--audit   also account for every other whole-word match of the name: other symbols, comments, strings, and an unaccounted list with the reason the server could not see each one (build tags, cfg, macros, untyped receivers). An empty list means no text search is needed. Implies --usage.\n--usage   split calls from other uses. --usage-source adds the text of other uses. --source shows [line, byte columns, text].\n--within  directory relative to the current one, like FILE. --root changes the base for both.\n--coverage adds the server, root and indexing state."
        );
        return Ok(());
    }
    ensure!(!path.starts_with('-'), "{usage}");
    let mut names = vec![];
    let mut options = json!({"path":path});
    let mut format = "occurrences";
    while let Some(arg) = args.next() {
        match arg? {
            "--json" => {}
            "--source" if format == "occurrences" => format = "sites",
            "--usage" if format == "occurrences" => format = "usage",
            "--usage-source" if format == "occurrences" => format = "usage_source",
            "--coverage" if options.get("coverage").is_none() => options["coverage"] = json!(true),
            "--audit" if options.get("audit").is_none() => options["audit"] = json!(true),
            "--exclude-tests" if options.get("exclude_tests").is_none() => {
                options["exclude_tests"] = json!(true)
            }
            "--root" if options.get("root").is_none() => {
                options["root"] = json!(args.next().ok_or(usage)??)
            }
            "--within" if options.get("within").is_none() => {
                options["within"] = json!(args.next().ok_or(usage)??)
            }
            name if !name.starts_with('-') => names.push(name),
            _ => return Err(usage.into()),
        }
    }
    ensure!((1..=16).contains(&names.len()), "{usage}");
    let batch = names.len() > 1;
    if batch {
        options["names"] = json!(names);
    } else {
        options["name"] = json!(names[0]);
    }
    if options["audit"] == true && format == "occurrences" {
        format = "usage";
    }
    options["format"] = json!(format);
    let mut session = crate::McpSession::cli()?;
    rebase(&session, &mut options)?;
    let params = json!({"name":"references","arguments":options});
    let (data, review) = query_session(&mut session, &params)?;
    if let Some(excluded) = review.as_ref().and_then(|r| r["excluded"].as_object()) {
        for (name, count) in excluded {
            eprintln!("{name}: no uses in scope, {count} elsewhere in the project");
        }
    }
    crate::write_json(&mut std::io::stdout().lock(), &data)?;
    let data = if params["arguments"]["coverage"] == true {
        &data["results"]
    } else {
        &data
    };
    ensure!(!data.is_null(), "no reference data");
    let incomplete =
        |row: &Value| row.is_null() || row["error"].is_string() || row["omitted"].is_number();
    let partial = if batch {
        names.iter().any(|name| incomplete(&data[*name]))
    } else {
        incomplete(data)
    };
    ensure!(
        !partial,
        "partial reference results, check errors and omitted lines"
    );
    Ok(())
}

// FILE and --within read the same way: from --root when given, otherwise from
// the current directory. A project-relative directory still works when the
// current directory has no such entry.
fn rebase(session: &crate::McpSession, options: &mut Value) -> Result<()> {
    let Some(raw) = options["within"].as_str().map(str::to_owned) else {
        return Ok(());
    };
    if options.get("root").is_some() {
        return Ok(());
    }
    let (root, _) = session.resolve(options["path"].as_str(), None)?;
    let local = session.cwd.join(&raw);
    if local.is_dir() {
        let local = local.canonicalize()?;
        let rel = local
            .strip_prefix(&root)
            .map_err(|_| format!("{raw} is outside project root {}", crate::lsp::disp(&root)))?;
        let rel = crate::rel_str(rel)?;
        options["within"] = json!(if rel.is_empty() { "." } else { &rel });
    } else {
        ensure!(
            root.join(&raw).is_dir(),
            "no directory {raw} here or in project root {}",
            crate::lsp::disp(&root)
        );
    }
    Ok(())
}

pub(crate) fn query_cli(params: &Value) -> Result<(Value, Option<Value>)> {
    // Keep the connection alive during a cold rust-analyzer index. Closing
    // a one-shot client here can discard the index on every invocation.
    let mut session = crate::McpSession::cli()?;
    query_session(&mut session, params)
}

pub(crate) fn query_session(
    session: &mut crate::McpSession,
    params: &Value,
) -> Result<(Value, Option<Value>)> {
    let deadline = Instant::now() + crate::mux::request_limit();
    let (data, failed, review) = loop {
        let reply = session.run_tool(params)?;
        if !reply.1 || reply.0 != crate::mux::INDEXING {
            break reply;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(
            remaining > std::time::Duration::from_secs(1),
            "workspace still indexing. It continues in the background, so run the same command again. STRUCTURED_TOOLS_TIMEOUT_SECS sets a longer wait"
        );
        std::thread::sleep(std::time::Duration::from_secs(1));
    };
    if failed {
        return Err(data.as_str().unwrap_or("symbol lookup failed").into());
    }
    Ok((data, review))
}

// One outline, one hierarchy preparation and one server. Context is opt-in:
// plain source reads remain available during indexing.
pub async fn inspect(pool: &Pool, source: &Source, symbol: &Value) -> Reply {
    let pos = symbols::selection(symbol)?;
    let mut src = source.clone();
    src.deadline =
        Some(Instant::now() + crate::mux::request_limit().min(std::time::Duration::from_secs(4)));
    let params = json!({"textDocument":{"uri":src.uri},"position":pos});
    let graph = async {
        let data = src
            .request(pool, "textDocument/prepareCallHierarchy", params)
            .await?;
        let [item] = items(&data) else {
            return Err(crate::Error::from("no unique call target"));
        };
        let query = |method| src.request(pool, method, json!({"item":item}));
        let (incoming, outgoing) = tokio::join!(
            query("callHierarchy/incomingCalls"),
            query("callHierarchy/outgoingCalls")
        );
        Ok((incoming, outgoing))
    };
    let diagnostics = src.request(
        pool,
        "textDocument/diagnostic",
        json!({"textDocument":{"uri":src.uri}}),
    );
    let (graph, diags) = tokio::join!(graph, diagnostics);
    let line = pos["line"].as_u64().ok_or("invalid symbol position")?;
    let mut out = json!({"line":line.saturating_add(1)});
    match graph {
        Ok((from, to)) => {
            out["callers"] = connections(&pool.root, &src.uri, from, "from");
            out["callees"] = connections(&pool.root, &src.uri, to, "to");
        }
        Err(e) => out["hierarchy_error"] = json!(e.to_string()),
    }
    out["diagnostics"] = match diags {
        Err(e) => json!({"error":e.to_string()}),
        Ok(data) => match data.get("items").unwrap_or(&data).as_array() {
            None => json!({"error":"diagnostics unavailable"}),
            Some(list) => short_list(
                list.iter()
                    .filter(|d| symbols::intersects(&symbol["range"], &d["range"]))
                    .map(|d| {
                        let line = d["range"]["start"]["line"]
                            .as_u64()
                            .unwrap_or_default()
                            .saturating_add(1);
                        let severity = match d["severity"].as_u64() {
                            Some(1) => "error",
                            Some(2) => "warning",
                            _ => "info",
                        };
                        let message = d["message"].as_str().unwrap_or_default();
                        format!("{line} {severity} {message}")
                    }),
            ),
        },
    };
    Ok(out)
}

fn short_list(iter: impl Iterator<Item = String>) -> Value {
    let mut list = Vec::new();
    for mut item in iter {
        if list.len() == 12 {
            list.push("… more".into());
            break;
        }
        if let Some((i, _)) = item.char_indices().nth(200) {
            item.truncate(i);
            item.push('…');
        }
        list.push(item);
    }
    json!(list)
}

fn connections(root: &Path, uri: &str, data: Reply, key: &str) -> Value {
    let list = match data {
        Ok(Value::Array(rows)) => rows,
        Ok(_) => return json!({"error":"hierarchy unavailable"}),
        Err(e) => return json!({"error":e.to_string()}),
    };
    // Give local edges priority before truncating a high-fanout graph.
    let local = |edge: &&Value| edge[key]["uri"].as_str() == Some(uri);
    let edges = list
        .iter()
        .filter(local)
        .chain(list.iter().filter(|e| !local(e)));
    short_list(edges.map(|edge| {
        let item = &edge[key];
        let name = item["name"].as_str().unwrap_or("?");
        let Some(uri) = item["uri"].as_str() else {
            return name.to_owned();
        };
        let path = symbols::display_path(root, uri);
        // The usage line is a better entry point than the declaration of
        // a caller that can span hundreds of lines.
        if key == "from" {
            let mut lines = items(&edge["fromRanges"])
                .iter()
                .filter_map(|r| r["start"]["line"].as_u64())
                .map(|n| n.saturating_add(1).to_string())
                .take(9)
                .collect::<Vec<_>>();
            lines.dedup();
            if !lines.is_empty() {
                if items(&edge["fromRanges"]).len() > 9 {
                    lines.push("…".to_owned());
                }
                return format!("{path}:{} {name}", lines.join(","));
            }
        }
        let line = item["selectionRange"]["start"]["line"]
            .as_u64()
            .or_else(|| item["range"]["start"]["line"].as_u64());
        match line {
            Some(n) => format!("{path}:{} {name}", n.saturating_add(1)),
            None => format!("{path} {name}"),
        }
    }))
}

#[test]
fn filter_multiple_positions_with_callers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let options = Options::parse(
        root,
        &json!({"names":["f","g"],"within":"src","exclude_tests":true}),
        true,
    )
    .unwrap();
    let mut data = json!({
        "f":{"calls":{"src/lib.rs":[7],"src/test_lib.rs":[9],"examples/use.rs":[1]},
             "multiple":{"src/lib.rs":{"7":3},"src/test_lib.rs":{"9":2},"examples/use.rs":{"1":4}}},
        "g":{"calls":{"src/test_lib.rs":[8]},"multiple":{"src/test_lib.rs":{"8":2}}}
    });
    options
        .finish(root, Path::new("src/lib.rs"), &mut data, false)
        .unwrap();
    assert_eq!(
        data["f"],
        json!({"calls":{"src/lib.rs":[7]},"multiple":{"src/lib.rs":{"7":3}}})
    );
    assert_eq!(data["g"], json!({"calls":{}}));
}

#[test]
fn test_file_conventions() {
    for name in [
        "pkg/api_test.go",
        "app/test_api.py",
        "src/tests.rs",
        "src/a.spec.ts",
        "__tests__/foo.js",
        "testdata/foo.c",
    ] {
        assert!(test_path(name), "{name}");
    }
    for name in [
        "testimony.go",
        "test_service.go",
        "tests/handler.go",
        "latest/src/lib.rs",
        "src/contest.py",
        "pkg/tests_impl.rs",
    ] {
        assert!(!test_path(name), "{name}");
    }
}

#[test]
fn preview_local_edges_first() {
    let mut list = (0..15)
        .map(|i| json!({"from":{"name":i.to_string()}}))
        .collect::<Vec<_>>();
    list.push(json!({"from":{"uri":"local","name":"sibling"},"fromRanges":[{"start":{"line":12}},{"start":{"line":13}}]}));
    let out = connections(Path::new("."), "local", Ok(json!(list)), "from");
    assert_eq!(out[0], "local:13,14 sibling");
    assert_eq!(out[12], "… more");
}
