//! Named CLI renames use the same validated plan, editor routing and feedback as MCP.
use crate::{McpSession, Result, calls, symbols, tools};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::Path;

const USAGE: &str =
    "usage: structured-tools rename FILE NAME NEW [--apply] [--keep-comments] [--full]";
const SAMPLE: usize = 4;

fn request(args: &[&str]) -> Result<(Value, bool)> {
    let [path, name, new, options @ ..] = args else {
        return Err(USAGE.into());
    };
    ensure!(
        args[..3]
            .iter()
            .all(|s| !s.starts_with('-') && !s.trim().is_empty()),
        "{USAGE}"
    );
    let (mut apply, mut full, mut keep) = (false, false, false);
    for option in options {
        match *option {
            "--apply" if !apply => apply = true,
            "--full" if !full => full = true,
            "--keep-comments" if !keep && path.ends_with(".go") => keep = true,
            _ => return Err(USAGE.into()),
        }
    }
    let mut params = json!({
        "name": if apply { "rename_symbol" } else { "rename_preview" },
        "arguments": {"path":path, "name":name, "new_name":new}
    });
    if keep {
        params["arguments"]["_keep_comments"] = json!(true);
    }
    if apply && full {
        params["arguments"]["format"] = json!("full");
    }
    Ok((params, full))
}

// Resolve a receiver-qualified Go spelling before the single rename request.
// The broker must still find this exact, absolute path in its current outline.
// A bare method name can suggest a qualified spelling but never select it.
fn go_target(outline: &Value, requested: &str) -> Result<String> {
    let rows = symbols::rows(outline);
    let symbol = symbols::resolve_rows(&rows, requested, true)?;
    let path = tools::string(&symbol, "name_path")?;
    ensure!(
        path == requested || requested.contains(['/', '.']),
        "use the qualified server name {path:?}"
    );
    Ok(format!("/{path}"))
}

// Only summarize the already validated edit. Never use a preview to reconstruct
// a write or replay an apply to obtain additional details.
fn preview(root: &Path, data: &Value) -> Result<Value> {
    let docs = data["documentChanges"]
        .as_array()
        .ok_or("missing rename preview")?;
    let mut count = 0;
    let mut sites = json!({});
    for doc in docs {
        let edits = doc["edits"].as_array().ok_or("missing rename edits")?;
        if count < SAMPLE && !edits.is_empty() {
            let uri = tools::string(&doc["textDocument"], "uri")?;
            let mut lines = vec![];
            for edit in edits.iter().take(SAMPLE - count) {
                let (line, _) =
                    symbols::coord(&edit["range"]["start"]).ok_or("missing rename position")?;
                lines.push(line.checked_add(1).ok_or("invalid rename line")?);
            }
            sites[symbols::display_path(root, uri)] = json!(lines);
        }
        count += edits.len();
    }
    let mut out =
        json!({"applied":false, "file_count":docs.len(), "edit_count":count, "sites":sites});
    if count > SAMPLE {
        out["omitted_edits"] = json!(count - SAMPLE);
    }
    Ok(out)
}

// Keep separate samples so common names cannot crowd out feature-gated uses.
// The underlying scan can itself be truncated. Preserve its flags and reason.
fn sample(review: &mut Value) {
    for key in ["remaining", "possible_cfg"] {
        let Some(files) = review.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        let mut count = 0;
        files.retain(|_, lines| {
            let Some(rows) = lines.as_array_mut() else {
                return true;
            };
            let keep = SAMPLE.saturating_sub(count);
            count += rows.len();
            rows.truncate(keep);
            !rows.is_empty()
        });
        if count > SAMPLE {
            review[format!("{key}_omitted")] = json!(count - SAMPLE);
        }
    }
}

pub fn cli(args: &[OsString]) -> Result<()> {
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if matches!(args.as_slice(), ["-h" | "--help"]) {
        println!(
            "{USAGE}\nPreview by default. Use the exact symbol or parent/child name from read. Go also accepts Type/Method. Use --keep-comments with gopls to leave all comments unchanged, including doc headers. --apply requests a fresh rename. Preview sites use project-relative paths and one-based lines. --full shows the complete plan or changed files and all available review hints. Inspect remaining matches, gaps and the diff. Run tests."
        );
        return Ok(());
    }
    let (mut params, full) = request(&args)?;
    let mut session = McpSession::cli()?;
    if args[0].ends_with(".go") && !args[1].starts_with(['/', '(']) {
        let symbols = json!({"name":"symbols","arguments":{"path":args[0]}});
        let (outline, _) = calls::query_session(&mut session, &symbols)?;
        params["arguments"]["name"] = json!(go_target(&outline, args[1])?);
    }
    let (mut data, review) = calls::query_session(&mut session, &params)?;
    if params["name"] == "rename_preview" {
        if !full {
            // Review paths use the project root even for invocations in a subdirectory.
            let (root, _) = session.resolve(Some(args[0]), None)?;
            data = preview(&root, &data)?;
        }
    } else {
        ensure!(
            data["applied"] == true,
            "unexpected rename reply, check state before retrying"
        );
    }
    if let Some(mut review) = review {
        if !full {
            sample(&mut review);
        }
        data["review"] = review;
    }
    crate::write_json(&mut std::io::stdout().lock(), &data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_requires_an_unambiguous_qualified_method() {
        let one = json!([{"name":"(*N).Sign"},{"name":"Zero"}]);
        assert_eq!(go_target(&one, "N/Sign").unwrap(), "/(*N).Sign");
        assert_eq!(go_target(&one, "N.Sign").unwrap(), "/(*N).Sign");
        assert_eq!(go_target(&one, "Zero").unwrap(), "/Zero");
        assert!(
            go_target(&one, "Sign")
                .unwrap_err()
                .to_string()
                .contains("(*N).Sign")
        );
        assert!(go_target(&one, "M/Sign").is_err());
        let ambiguous = json!([{"name":"(*N).Sign"},{"name":"(N).Sign"}]);
        assert!(go_target(&ambiguous, "N/Sign").is_err());
    }

    #[test]
    fn require_explicit_apply() {
        let mut args = vec!["a.go", "(*Int).Add", "Sum"];
        let (p, full) = request(&args).unwrap();
        assert_eq!(
            p,
            json!({"name":"rename_preview","arguments":{"path":"a.go","name":"(*Int).Add","new_name":"Sum"}})
        );
        assert!(!full);
        assert_eq!(
            request(&["a.go", "N/F", "G", "--keep-comments"]).unwrap().0["arguments"]["_keep_comments"],
            true
        );
        assert!(request(&["a.rs", "f", "g", "--keep-comments"]).is_err());
        args.push("--full");
        assert_eq!(request(&args).unwrap().0, p);
        args.push("--apply");
        let (p, full) = request(&args).unwrap();
        assert!(full);
        assert_eq!(p["name"], "rename_symbol");
        assert_eq!(p["arguments"]["format"], "full");
        args.push("--apply");
        assert!(request(&args).is_err());
        assert!(request(&["a.go", "f", "--apply"]).is_err());
        assert!(request(&["a.go", "f", "g", "--apply", "--typo"]).is_err());
    }

    #[test]
    fn count_all_edits_even_when_sites_are_clipped() {
        let cwd = std::env::current_dir().unwrap();
        let uri = |name| crate::lsp::file_uri(&cwd.join(name)).unwrap();
        let edit = json!({"range":{"start":{"line":2,"character":0}}});
        let data = json!({"documentChanges":[
            {"textDocument":{"uri":uri("a.rs")},"edits":[edit]},
            {"textDocument":{"uri":uri("b.rs")},"edits":vec![edit; 6]}
        ]});
        assert_eq!(
            preview(&cwd, &data).unwrap(),
            json!({
                "applied":false,"file_count":2,"edit_count":7,
                "sites":{"a.rs":[3],"b.rs":[3,3,3]},"omitted_edits":3
            })
        );
    }

    #[test]
    fn keep_gaps_and_separate_hint_counts() {
        let mut review = json!({"partial":true,"truncated":true,"reason":"gap",
            "remaining":{"a":[1,2],"b":[3,4,5],"c":[6,7]},"possible_cfg":{"d":[1,2,3,4,5]}});
        sample(&mut review);
        assert_eq!(
            review,
            json!({"partial":true,"truncated":true,"reason":"gap",
            "remaining":{"a":[1,2],"b":[3,4]},"remaining_omitted":3,
            "possible_cfg":{"d":[1,2,3,4]},"possible_cfg_omitted":1})
        );
    }
}
