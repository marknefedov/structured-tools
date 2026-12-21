//! Reuse a single language-server snapshot for related reads.
use crate::{Result, calls, symbols, tools::Source};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Write};

const USAGE: &str = "usage: structured-tools read FILE [NAME... | --match TEXT]";
const OUTLINE_LIMIT: usize = 80;

pub(crate) fn batch(src: &Source, outline: &Value, names: &[Value]) -> Result<Value> {
    ensure!((1..=16).contains(&names.len()), "expected 1 to 16 names");
    let rows = symbols::rows(outline);
    let mut results = Vec::new();
    let mut remaining = crate::lsp::MAX_SOURCE_BYTES as usize;
    for (i, name) in names.iter().enumerate() {
        let q = name
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("expected nonempty names")?;
        ensure!(!names[..i].contains(name), "duplicate name {q}");
        let resolved = symbols::resolve_rows(&rows, q, true)
            .and_then(|row| symbols::with_source(&src.text, src.encoding, row));
        let item = match resolved {
            Ok(row) => {
                remaining = remaining
                    .checked_sub(row["source"].as_str().unwrap().len())
                    .ok_or("combined reads exceed source limit")?;
                row
            }
            Err(err) => json!({"error":err.to_string()}),
        };
        results.push(item);
    }
    Ok(Value::Array(results))
}

fn label(row: &Value) -> Result<String> {
    let name = row["name_path"].as_str().ok_or("missing symbol path")?;
    let range = &row["range"];
    let (a, _) = symbols::coord(&range["start"]).ok_or("missing symbol start")?;
    let (b, c) = symbols::coord(&range["end"]).ok_or("missing symbol end")?;
    let start = a.saturating_add(1);
    let end = b.saturating_add(u64::from(c != 0)).max(start);
    Ok(format!("{start}-{end} {name}"))
}

fn outline(data: &Value, filter: Option<&str>, out: &mut impl Write) -> Result<()> {
    ensure!(data.is_array(), "no document symbols");
    let needle = filter.map(str::to_lowercase);
    let mut count = 0;
    for row in symbols::rows(data) {
        let path = row["name_path"].as_str().unwrap();
        let show = match &needle {
            Some(part) => {
                let key = if part.contains('/') {
                    path
                } else {
                    row["name"].as_str().unwrap()
                };
                key.to_lowercase().contains(part)
            }
            None => {
                !path.contains('/')
                    || matches!(
                        row["kind"].as_u64(),
                        Some(2 | 3 | 5 | 6 | 9 | 10 | 11 | 12 | 23)
                    )
            }
        };
        if show {
            count += 1;
            if count <= OUTLINE_LIMIT {
                writeln!(out, "{}", label(&row)?)?;
            }
        }
    }
    ensure!(count > 0, "no matching document symbols");
    if count > OUTLINE_LIMIT {
        writeln!(
            out,
            "{} more, narrow with --match TEXT",
            count - OUTLINE_LIMIT
        )?;
    }
    Ok(())
}

// An attached editor may hold unsaved text. Anything short of a clear answer
// from a running broker means disk is the only copy we know about.
fn shared(file: &str) -> bool {
    let root = crate::McpSession::cli()
        .and_then(|s| s.resolve(Some(file), None))
        .map(|(root, _)| root);
    let Ok(root) = root else {
        return false;
    };
    let Some(mut broker) = crate::broker::Client::existing(&root) else {
        return false;
    };
    let status = json!({"name":"status","arguments":{"include_available":false}});
    broker.call_existing(&status).is_ok_and(|(data, _)| {
        crate::tools::items(&data["sessions"])
            .iter()
            .any(|s| s["editors"].as_u64().is_some_and(|n| n > 0))
    })
}

pub fn cli(args: &[OsString]) -> Result<()> {
    let args = args
        .iter()
        .map(|s| s.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let Some((&file, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    if matches!(file, "-h" | "--help") {
        println!(
            "{USAGE}\nPrint whole declarations by name, or list the file's symbols with one-based lines when no name is given. NAME is a unique name or Type/method, up to 16. --match filters the list by substring. Go, Python, Rust, JS and TS are read from disk in milliseconds. Other languages, and files open in a connected editor, go through the language server."
        );
        return Ok(());
    }
    ensure!(!file.starts_with('-') && !file.is_empty(), "{USAGE}");
    let mut out = io::stdout().lock();
    let request = match rest {
        [] => Some((&[][..], None)),
        ["--match", s] if !s.is_empty() => Some((&[][..], Some(*s))),
        names if names.len() <= 16 && names.iter().all(|s| !s.starts_with('-')) => {
            Some((names, None))
        }
        _ => None,
    };
    if let Some((names, filter)) = request
        && !shared(file)
        && let Some(text) = crate::peek::local(std::path::Path::new(file), names, filter)
    {
        out.write_all(text.as_bytes())?;
        return Ok(());
    }
    if rest.is_empty() || rest.first() == Some(&"--match") {
        let filter = match rest {
            [] => None,
            [_, s] if !s.is_empty() => Some(*s),
            _ => return Err(USAGE.into()),
        };
        let params = json!({"name":"symbols","arguments":{"path":file}});
        let (data, _) = calls::query_cli(&params)?;
        return outline(&data, filter, &mut out);
    }
    ensure!(
        rest.len() <= 16 && rest.iter().all(|s| !s.starts_with('-') && !s.is_empty()),
        "{USAGE}"
    );
    let params =
        json!({"name":"read_symbol","arguments":{"path":file,"name":rest,"format":"full"}});
    let (data, _) = calls::query_cli(&params)?;
    let rows = data
        .as_array()
        .filter(|r| r.len() == rest.len())
        .ok_or("invalid batch response")?;
    let mut ok = true;
    for (name, row) in rest.iter().zip(rows) {
        if let Some(err) = row["error"].as_str() {
            eprintln!("{name}: {err}");
            ok = false;
        } else {
            let source = row["source"].as_str().ok_or("missing source")?;
            writeln!(out, "{}\n{source}", label(row)?)?;
        }
    }
    ensure!(ok, "one or more reads failed");
    Ok(())
}
