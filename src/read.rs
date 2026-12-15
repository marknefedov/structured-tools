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
            "{USAGE}\nList top-level symbols and methods with one-based lines. --match filters names by substring (include / for paths). Pass 1 to 16 unique names or parent/child paths for source."
        );
        return Ok(());
    }
    ensure!(!file.starts_with('-') && !file.is_empty(), "{USAGE}");
    let mut out = io::stdout().lock();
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
