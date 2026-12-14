//! Read-only diagnostics for a small set of files after manual edits.
use crate::{McpSession, Result, calls::query_session};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Write};

const USAGE: &str = "usage: structured-tools check FILE... (1 to 16 files)\n       structured-tools check FILE --uses NAME... (1 to 16 names)";
const LIMIT: usize = 12;

fn brief(message: &str) -> String {
    let mut chars = message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c });
    let mut text: String = chars.by_ref().take(240).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

fn report(path: &str, data: &Value, out: &mut impl Write) -> Result<(usize, usize)> {
    let mut issues = Vec::new();
    for row in data.as_array().ok_or("expected diagnostic items")? {
        let severity = match row["severity"].as_u64() {
            Some(3 | 4) => continue,
            Some(level @ (1 | 2)) => level,
            _ => 0,
        };
        let start = &row["range"]["start"];
        let coord = |key: &str| {
            start[key]
                .as_u64()
                .and_then(|n| n.checked_add(1))
                .ok_or("invalid diagnostic position")
        };
        let message = row["message"]
            .as_str()
            .ok_or("missing diagnostic message")?;
        issues.push((severity, coord("line")?, coord("character")?, message));
    }
    // Keep errors visible even if warnings consume the display budget.
    issues.sort_by_key(|&(s, line, col, _)| (s == 0, s, line, col));
    let errors = issues.iter().filter(|i| i.0 == 1).count();
    let warnings = issues.iter().filter(|i| i.0 == 2).count();
    for &(severity, line, col, message) in issues.iter().take(LIMIT) {
        let level = match severity {
            1 => "error",
            2 => "warning",
            _ => "diagnostic",
        };
        writeln!(out, "{path}:{line}:{col} {level} {}", brief(message))?;
    }
    if issues.len() > LIMIT {
        writeln!(
            out,
            "{path}: {} more diagnostics omitted",
            issues.len() - LIMIT
        )?;
    }
    Ok((errors, warnings))
}

// Inform each warm project about the whole batch before checking its first
// file. Otherwise the result for a caller can depend on argument order.
fn changes(session: &McpSession, files: &[&str]) -> BTreeMap<usize, Vec<String>> {
    if files.len() == 1 {
        return BTreeMap::new();
    }
    let mut projects = BTreeMap::new();
    for (i, &file) in files.iter().enumerate() {
        if let Ok((root, Some(rel))) = session.resolve(Some(file), None)
            && crate::project_file(&root, &crate::simplified(&root).join(&rel)).is_ok()
        {
            projects.entry(root).or_insert((i, vec![])).1.push(rel);
        }
    }
    projects
        .into_values()
        .filter(|(_, paths)| paths.len() > 1)
        .collect()
}

#[derive(Default)]
struct Totals {
    checked: usize,
    total: usize,
    errors: usize,
    warnings: usize,
}

impl Totals {
    fn check(&mut self, session: &mut McpSession, mut args: Value, out: &mut impl Write) {
        self.total += 1;
        args["fresh"] = json!(true);
        let params = json!({"name":"diagnostics","arguments":args});
        let path = params["arguments"]["path"].as_str().unwrap();
        let result = query_session(session, &params).and_then(|(data, _)| report(path, &data, out));
        match result {
            Ok((e, w)) => {
                self.checked += 1;
                self.errors += e;
                self.warnings += w;
            }
            Err(err) => eprintln!(
                "{path}: diagnostics unavailable: {}",
                brief(&err.to_string())
            ),
        }
    }
}

// Keep every lookup and diagnostic rooted in the original project. A
// reference can be outside cwd or under a different project marker.
fn uses(
    session: &mut McpSession,
    file: &str,
    names: &[&str],
    totals: &mut Totals,
    out: &mut impl Write,
) -> Result<bool> {
    let (root, path) = session.resolve(Some(file), None)?;
    let path = path.ok_or("expected an existing source file")?;
    let root = crate::simplified(&root)
        .to_str()
        .ok_or("non-UTF-8 root")?
        .to_owned();
    // Notify and check the definition before querying references. Otherwise
    // Pyright can bind the caller to the previous version of the definition.
    totals.check(
        session,
        json!({"root":root,"path":path,"changed":[path]}),
        out,
    );
    let params = json!({"name":"references","arguments":{
        "root":root,"path":path,"names":names,"within":".","format":"occurrences"
    }});
    let (rows, _) = query_session(session, &params)?;
    let mut others = BTreeSet::new();
    let mut complete = true;
    for name in names {
        let row = &rows[*name];
        if let Some(reason) = row["error"].as_str() {
            eprintln!("{name}: {}", brief(reason));
            complete = false;
            continue;
        }
        let files = row.as_object().ok_or("expected reference locations")?;
        others.extend(files.keys().filter(|p| **p != path));
    }
    let omitted = others.len().saturating_sub(15);
    if omitted != 0 {
        eprintln!("{omitted} reference files omitted, run project checks");
        complete = false;
    }
    for other in others.into_iter().take(15) {
        totals.check(session, json!({"root":root,"path":other}), out);
    }
    Ok(complete)
}

pub fn cli(args: &[OsString]) -> Result<()> {
    if matches!(args, [flag] if flag == "-h" || flag == "--help") {
        println!(
            "{USAGE}\n--uses checks the definition and up to 15 other files referencing the named symbols in the active build. Missing names or omitted files exit nonzero.\nShow up to {LIMIT} diagnostics per file at one-based LSP positions. Errors or unavailable diagnostics set a nonzero exit code. Warnings alone succeed."
        );
        return Ok(());
    }
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let valid = |args: &[&str]| {
        (1..=16).contains(&args.len())
            && args
                .iter()
                .all(|arg| !arg.trim().is_empty() && !arg.starts_with('-'))
    };
    let mut session = McpSession::cli()?;
    let mut totals = Totals::default();
    let mut out = io::stdout().lock();
    let complete = match args.as_slice() {
        [file, "--uses", names @ ..] if valid(&[file]) && valid(names) => {
            uses(&mut session, file, names, &mut totals, &mut out)?
        }
        files if valid(files) => {
            let mut updates = changes(&session, files);
            for (i, path) in files.iter().enumerate() {
                let mut args = json!({"path":path});
                if let Some(paths) = updates.remove(&i) {
                    args["changed"] = json!(paths);
                }
                totals.check(&mut session, args, &mut out);
            }
            true
        }
        _ => return Err(USAGE.into()),
    };
    let Totals {
        checked,
        total,
        errors,
        warnings,
    } = totals;
    let summary = format!("checked {checked}/{total}, errors {errors}, warnings {warnings}");
    ensure!(complete && checked == total && errors == 0, "{summary}");
    writeln!(out, "{summary}")?;
    Ok(())
}

#[test]
fn bounded_report() {
    let row = |severity| {
        json!({"severity":severity,"range":{"start":{"line":2,"character":0}},
            "message":"first\nsecond"})
    };
    let mut rows = vec![row(2); LIMIT];
    rows.extend([row(3), row(4), row(1)]);
    let mut out = vec![];
    let counts = report("file", &Value::Array(rows), &mut out).unwrap();
    assert_eq!(counts, (1, LIMIT));
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("file:3:1 error first second\n"));
    assert!(text.ends_with("file: 1 more diagnostics omitted\n"));
    assert_eq!(text.lines().count(), LIMIT + 1);
    assert!(report("file", &json!([{"severity":1}]), &mut vec![]).is_err());
}
