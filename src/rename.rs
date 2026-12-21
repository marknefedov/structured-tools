//! Named CLI renames use the same validated plan, editor routing and feedback as MCP.
use crate::{McpSession, Result, calls, symbols, tools};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::Path;

const USAGE: &str = "usage: structured-tools rename FILE NAME=NEW... [FILE NAME=NEW...] [--apply] [--keep-comments] [--full]\n       structured-tools rename FILE NAME NEW [--apply] [--keep-comments] [--full]";
const SAMPLE: usize = 4;
const LIMIT: usize = 32;

#[derive(Debug, PartialEq)]
struct Job<'a> {
    path: &'a str,
    name: &'a str,
    new: &'a str,
}

#[derive(Debug, Default, PartialEq)]
struct Request<'a> {
    jobs: Vec<Job<'a>>,
    apply: bool,
    full: bool,
    keep: bool,
}

fn request<'a>(args: &[&'a str]) -> Result<Request<'a>> {
    let mut out = Request::default();
    let mut words = vec![];
    for arg in args {
        match *arg {
            "--apply" if !out.apply => out.apply = true,
            "--full" if !out.full => out.full = true,
            "--keep-comments" if !out.keep => out.keep = true,
            word if !word.starts_with('-') && !word.trim().is_empty() => words.push(word),
            _ => return Err(USAGE.into()),
        }
    }
    if let [path, name, new] = words[..]
        && !name.contains('=')
        && !new.contains('=')
    {
        out.jobs.push(Job { path, name, new });
    } else {
        let mut file = None;
        let mut used = true;
        for word in words {
            // The new name is an identifier, so split at the last sign.
            if let Some((name, new)) = word.rsplit_once('=') {
                let path = file.ok_or(USAGE)?;
                ensure!(!name.is_empty() && !new.is_empty(), "{USAGE}");
                out.jobs.push(Job { path, name, new });
                used = true;
            } else {
                ensure!(used, "{USAGE}");
                (file, used) = (Some(word), false);
            }
        }
        ensure!(used && !out.jobs.is_empty(), "{USAGE}");
    }
    ensure!(out.jobs.len() <= LIMIT, "expected up to {LIMIT} renames");
    ensure!(
        !out.keep || out.jobs.iter().all(|j| j.path.ends_with(".go")),
        "--keep-comments requires Go files"
    );
    Ok(out)
}

// Resolve Type/method and similar spellings before the single rename request.
// The broker must still find this exact, absolute path in its current outline.
pub(crate) fn target(outline: &Value, requested: &str) -> Result<String> {
    let rows = symbols::rows(outline);
    let symbol = symbols::resolve_rows(&rows, requested, true)?;
    let path = tools::string(&symbol, "name_path")?;
    // A bare method name can suggest a qualified spelling, never select it.
    let bare = !requested.contains(['/', '.', ':', '#']);
    ensure!(
        !bare || symbol["name"] == requested,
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

fn run(session: &mut McpSession, job: &Job<'_>, req: &Request<'_>, last: bool) -> Result<Value> {
    let mut params = json!({
        "name": if req.apply { "rename_symbol" } else { "rename_preview" },
        "arguments": {"path":job.path, "name":job.name, "new_name":job.new}
    });
    if req.keep {
        params["arguments"]["_keep_comments"] = json!(true);
    }
    if req.apply {
        if req.full {
            params["arguments"]["format"] = json!("full");
        }
        // Later renames in the batch can fix what an earlier one reports.
        if !last {
            params["arguments"]["feedback"] = json!(false);
        }
    }
    if !job.name.starts_with(['/', '(']) {
        let symbols = json!({"name":"symbols","arguments":{"path":job.path}});
        let (outline, _) = calls::query_session(session, &symbols)?;
        params["arguments"]["name"] = json!(target(&outline, job.name)?);
    }
    let (mut data, review) = calls::query_session(session, &params)?;
    if !req.apply {
        if !req.full {
            // Review paths use the project root even for invocations in a subdirectory.
            let (root, _) = session.resolve(Some(job.path), None)?;
            data = preview(&root, &data)?;
        }
    } else {
        ensure!(
            data["applied"] == true,
            "unexpected rename reply, check state before retrying"
        );
    }
    if let Some(mut review) = review {
        if let Some(audit) = review.as_object_mut().and_then(|r| r.remove("audit")) {
            data["audit"] = audit;
        }
        if !req.full {
            sample(&mut review);
        }
        if review.as_object().is_some_and(|r| !r.is_empty()) {
            data["review"] = review;
        }
    }
    Ok(data)
}

pub fn cli(args: &[OsString]) -> Result<()> {
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if matches!(args.as_slice(), ["-h" | "--help"]) {
        println!(
            "{USAGE}\nRename declarations and every reference across files with the language server. Example\n  rename src/map.ts Map/clear=reset Map/values=items src/base.ts Base/_add=_track --apply\nNAME is a unique name or Type/method declared in FILE. Without --apply nothing is written, so go straight to --apply in a Git checkout and read git diff.\naudit accounts for every other whole-word match of the old name: other symbols, comments, strings, and an unaccounted list with the reason the server could not see each one. An empty list means no text search is needed.\n--keep-comments leaves Go comments unchanged. --full lists every edit or changed file."
        );
        return Ok(());
    }
    let req = request(&args)?;
    let mut session = McpSession::cli()?;
    let mut out = std::io::stdout().lock();
    if let [job] = req.jobs.as_slice() {
        let data = run(&mut session, job, &req, true)?;
        crate::write_json(&mut out, &data)?;
        return Ok(());
    }
    // One line per rename. Stop at the first failure and say what was written.
    for (i, job) in req.jobs.iter().enumerate() {
        match run(&mut session, job, &req, i + 1 == req.jobs.len()) {
            Ok(mut data) => {
                data["name"] = json!(job.name);
                data["new_name"] = json!(job.new);
                crate::write_json(&mut out, &data)?;
            }
            Err(e) => {
                let left = req.jobs.len() - i - 1;
                let done = if req.apply { "applied" } else { "previewed" };
                return Err(e.context(format!(
                    "{} {}: {i} {done}, this one failed, {left} not attempted",
                    job.path, job.name
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_require_an_unambiguous_qualified_method() {
        let one = json!([{"name":"(*N).Sign"},{"name":"Zero"}]);
        assert_eq!(target(&one, "N/Sign").unwrap(), "/(*N).Sign");
        assert_eq!(target(&one, "N.Sign").unwrap(), "/(*N).Sign");
        assert_eq!(target(&one, "Zero").unwrap(), "/Zero");
        let err = target(&one, "Sign").unwrap_err().to_string();
        assert!(err.contains("(*N).Sign"), "{err}");
        assert!(target(&one, "M/Sign").is_err());
        let ambiguous = json!([{"name":"(*N).Sign"},{"name":"(N).Sign"}]);
        assert!(target(&ambiguous, "N/Sign").is_err());
        let rust = json!([{"name":"impl N","children":[{"name":"sign"}]}]);
        assert_eq!(target(&rust, "N::sign").unwrap(), "/impl N/sign");
        assert_eq!(target(&rust, "sign").unwrap(), "/impl N/sign");
    }

    #[test]
    fn parse_single_and_batch_requests() {
        let job = |path, name, new| Job { path, name, new };
        let r = request(&["a.go", "(*Int).Add", "Sum"]).unwrap();
        assert_eq!(r.jobs, [job("a.go", "(*Int).Add", "Sum")]);
        assert!(!r.apply && !r.full && !r.keep);
        let r = request(&["--apply", "a.go", "N/F", "G", "--full", "--keep-comments"]).unwrap();
        assert!(r.apply && r.full && r.keep);
        let r = request(&["a.ts", "A/b=c", "d=e", "b.ts", "f=g", "--apply"]).unwrap();
        assert_eq!(
            r.jobs,
            [
                job("a.ts", "A/b", "c"),
                job("a.ts", "d", "e"),
                job("b.ts", "f", "g")
            ]
        );
        for bad in [
            &["a.go", "f"][..],
            &["a.go", "f", "g", "--typo"],
            &["a.go", "f", "g", "--apply", "--apply"],
            &["a.rs", "f", "g", "--keep-comments"],
            &["a=b"],
            &["a.go", "a=b", "c.go"],
            &["a.go", "b.go", "a=b"],
            &["a.go", "=b"],
            &["a.go", "a="],
            &[],
        ] {
            assert!(request(bad).is_err(), "{bad:?}");
        }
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
