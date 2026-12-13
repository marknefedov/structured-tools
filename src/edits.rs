//! Validate an entire WorkspaceEdit before publishing any file. The broker
//! serializes mutations. Other programs may still modify a file concurrently.
use crate::{
    lsp::Pool,
    symbols,
    tools::{Source, byte_offset, file_uri, uri_key, uri_path},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::NamedTempFile;

pub async fn structural(
    pool: &Pool,
    src: &Source,
    name: &str,
    symbol: &Value,
    args: &Value,
) -> Result<Value> {
    let mut range = symbol["range"].clone();
    ensure!(range["start"] != range["end"], "empty symbol range");
    if let Some(uri) = symbol["uri"].as_str() {
        ensure!(
            file_uri(&uri_path(&pool.root, uri)?)? == src.uri,
            "symbol belongs to another file"
        );
    }
    let started = SystemTime::now();
    let content = if name == "safe_delete_symbol" {
        ensure!(
            symbol["selectionRange"].is_object()
                && symbols::contains(&range, &symbol["selectionRange"]),
            "safe deletion requires an explicit name range"
        );
        let refs = src
            .request(
                pool,
                "textDocument/references",
                json!({
                    "textDocument":{"uri":src.uri},"position":symbols::selection(symbol)?,
                    "context":{"includeDeclaration":true}
                }),
            )
            .await?;
        let refs = refs
            .as_array()
            .context("server could not verify references")?;
        let mut declaration = false;
        for r in refs {
            ensure!(
                r["uri"].as_str().is_some_and(|uri| uri_key(uri) == src.uri)
                    && symbols::contains(&range, &r["range"]),
                "symbol is still referenced at {r}"
            );
            declaration |= symbols::intersects(&symbol["selectionRange"], &r["range"]);
        }
        ensure!(declaration, "server did not confirm the declaration");
        ""
    } else {
        match name {
            "insert_before_symbol" => range["end"] = range["start"].clone(),
            "insert_after_symbol" => range["start"] = range["end"].clone(),
            _ => (),
        }
        args["content"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("expected nonempty content")?
    };
    let edit = json!({"changes":{(src.uri.clone()):[{"range":range,"newText":content}]}});
    apply(pool, src, edit, args, started, 0)
}

fn transform(text: &str, edits: &Value) -> Result<String> {
    let mut changes = vec![];
    for edit in edits.as_array().context("expected text edits")? {
        ensure!(
            edit.get("annotationId").is_none(),
            "annotated edits require review"
        );
        let start = byte_offset(text, &edit["range"]["start"]).context("invalid edit start")?;
        let end = byte_offset(text, &edit["range"]["end"]).context("invalid edit end")?;
        ensure!(start <= end, "reversed edit");
        let replacement = edit["newText"].as_str().context("missing newText")?;
        changes.push((start, end, replacement));
    }
    changes.sort_by_key(|&(start, end, _)| (start, end));
    let mut result = String::new();
    let mut offset = 0;
    for (start, end, new) in changes {
        ensure!(start >= offset, "overlapping edits");
        result.push_str(&text[offset..start]);
        result.push_str(new);
        offset = end;
    }
    result.push_str(&text[offset..]);
    Ok(result)
}

fn stage(path: &Path, text: &str) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(path.parent().context("no parent")?)?;
    file.write_all(text.as_bytes())?;
    file.as_file()
        .set_permissions(path.metadata()?.permissions())?;
    file.as_file().sync_all()?;
    Ok(file)
}

struct Change {
    path: PathBuf,
    before: String,
    after: String,
}
impl Change {
    fn check(&self) -> Result<()> {
        ensure!(
            self.path.canonicalize()? == self.path
                && fs::read_to_string(&self.path)? == self.before,
            "{} changed during edit",
            self.path.display()
        );
        Ok(())
    }
}

pub fn apply(
    pool: &Pool,
    src: &Source,
    edit: Value,
    args: &Value,
    started: SystemTime,
    version: u64,
) -> Result<Value> {
    let mut files = vec![];
    ensure!(
        edit.get("changes").is_none() || edit.get("documentChanges").is_none(),
        "ambiguous edit"
    );
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            files.push((uri.as_str(), edits));
        }
    } else if let Some(changes) = edit["documentChanges"].as_array() {
        for change in changes {
            ensure!(
                change.get("kind").is_none(),
                "resource operations are unsupported"
            );
            let doc = &change["textDocument"];
            let uri = doc["uri"].as_str().context("missing edit URI")?;
            ensure!(
                doc["version"].is_null() || (uri_key(uri) == src.uri && doc["version"] == version),
                "unverified document version"
            );
            files.push((uri, &change["edits"]));
        }
    } else {
        bail!("no workspace edit returned");
    }
    ensure!(!files.is_empty(), "no files to edit");
    let mut paths = HashSet::new();
    let mut changes = vec![];
    let source = uri_path(&pool.root, &src.uri)?;
    ensure!(
        fs::read_to_string(&source)? == *src.text,
        "source changed during query"
    );
    for (uri, edits) in files {
        let path = uri_path(&pool.root, uri)?;
        ensure!(
            paths.insert(path.clone()),
            "multiple edits for the same file"
        );
        let before = fs::read_to_string(&path)?;
        if path == source {
            ensure!(before == *src.text, "changed source");
        } else {
            ensure!(
                path.metadata()?.modified()? <= started,
                "rename target changed during query"
            );
        }
        let after = transform(&before, edits)?;
        changes.push(Change {
            path,
            before,
            after,
        });
    }
    if args["dry_run"] == true {
        return Ok(edit);
    }
    let staged = changes
        .iter()
        .map(|c| stage(&c.path, &c.after))
        .collect::<Result<Vec<_>>>()?;
    for (index, (c, tmp)) in changes.iter().zip(staged).enumerate() {
        let publish = || -> Result<()> {
            c.check()?;
            tmp.persist(&c.path)?;
            Ok(())
        };
        if let Err(err) = publish() {
            for previous in changes[..index].iter().rev() {
                ensure!(
                    fs::read_to_string(&previous.path)? == previous.after,
                    "{err}. Concurrent change prevented rollback of {}",
                    previous.path.display()
                );
                stage(&previous.path, &previous.before)?
                    .persist(&previous.path)
                    .context("rollback failed")?;
            }
            return Err(err);
        }
    }
    Ok(
        json!({"applied":true,"files":changes.iter().map(|c|c.path.strip_prefix(&*pool.root).unwrap()).collect::<Vec<_>>()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_edits_and_overlap() {
        let edit = |start: u32, end: u32| json!({"range":{"start":{"line":0,"character":start},"end":{"line":0,"character":end}},"newText":"x"});
        assert_eq!(
            transform("🦀ab\r\n", &json!([edit(3, 4), edit(0, 2)])).unwrap(),
            "xax\r\n"
        );
        assert!(transform("abc", &json!([edit(0, 2), edit(1, 3)])).is_err());
    }
    #[test]
    fn validate_before_publishing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir(&root).unwrap();
        let file = root.join("lib.rs");
        fs::write(&file, "abc").unwrap();
        let outside = temp.path().join("other.rs");
        fs::write(&outside, "def").unwrap();
        let pool = Pool::new(root.canonicalize().unwrap());
        let src = Source::load(&file.canonicalize().unwrap()).unwrap();
        let edit = json!({"documentChanges":[{"textDocument":{"uri":src.uri},"edits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"newText":"z"}]},
            {"textDocument":{"uri":file_uri(&outside).unwrap()},"edits":[]}]});
        assert!(apply(&pool, &src, edit, &json!({}), SystemTime::now(), 1).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "abc");
    }
}
