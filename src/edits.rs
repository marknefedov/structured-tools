//! Validate an entire WorkspaceEdit before publishing any file. The broker
//! serializes mutations. Other programs may still modify a file concurrently.
use crate::{
    Result,
    mux::Pool,
    symbols,
    tools::{Source, encoded_offset, file_uri, uri_key, uri_path},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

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
            .ok_or("server could not verify references")?;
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
            .ok_or("expected nonempty content")?
    };
    let edit = json!({"changes":{(src.uri.clone()):[{"range":range,"newText":content}]}});
    apply(pool, src, edit, args, started, 0).await
}

fn transform(text: &str, edits: &Value, encoding: &str) -> Result<String> {
    let mut changes = vec![];
    for edit in edits.as_array().ok_or("expected text edits")? {
        ensure!(
            edit.get("annotationId").is_none(),
            "annotated edits require review"
        );
        let start =
            encoded_offset(text, &edit["range"]["start"], encoding).ok_or("invalid edit start")?;
        let end =
            encoded_offset(text, &edit["range"]["end"], encoding).ok_or("invalid edit end")?;
        ensure!(start <= end, "reversed edit");
        let replacement = edit["newText"].as_str().ok_or("missing newText")?;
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

struct Staged(PathBuf);

impl Staged {
    fn create(path: &Path, text: &str) -> Result<Self> {
        let dir = path.parent().ok_or("no parent")?;
        let permissions = path.metadata()?.permissions();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".structured-tools-{pid}-{n}.tmp"));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&tmp) {
                Ok(mut file) => {
                    let staged = Self(tmp);
                    file.write_all(text.as_bytes())?;
                    file.set_permissions(permissions)?;
                    file.sync_all()?;
                    return Ok(staged);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn persist(mut self, target: &Path) -> Result<()> {
        fs::rename(&self.0, target)?;
        self.0.clear();
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub struct Plan {
    pub source: Source,
    pub changes: Vec<Change>,
    pub preview: bool,
    started: SystemTime,
}
pub struct Change {
    pub uri: String,
    edits: Value,
    version: Value,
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

pub async fn apply(
    pool: &Pool,
    src: &Source,
    edit: Value,
    args: &Value,
    started: SystemTime,
    version: i64,
) -> Result<Value> {
    let mut files = vec![];
    ensure!(
        edit.get("changes").is_none() || edit.get("documentChanges").is_none(),
        "ambiguous edit"
    );
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            files.push((uri.as_str(), edits, Value::Null));
        }
    } else if let Some(changes) = edit["documentChanges"].as_array() {
        for change in changes {
            ensure!(
                change.get("kind").is_none(),
                "resource operations are unsupported"
            );
            let doc = &change["textDocument"];
            let uri = doc["uri"].as_str().ok_or("missing edit URI")?;
            ensure!(
                uri_key(uri) != src.uri || doc["version"].is_null() || doc["version"] == version,
                "unverified document version"
            );
            files.push((uri, &change["edits"], doc["version"].clone()));
        }
    } else {
        return Err("no workspace edit returned".into());
    }
    ensure!(!files.is_empty(), "no files to edit");
    let mut paths = HashSet::new();
    let mut changes = vec![];
    for (uri, edits, doc_version) in files {
        let path = uri_path(&pool.root, uri)?;
        ensure!(
            paths.insert(path.clone()),
            "multiple edits for the same file"
        );
        changes.push(Change {
            uri: file_uri(&path)?,
            path,
            edits: edits.clone(),
            version: doc_version,
            before: String::new(),
            after: String::new(),
        });
    }
    pool.apply(Plan {
        source: src.clone(),
        changes,
        started,
        preview: args["dry_run"] == true,
    })
    .await
}

impl Plan {
    pub fn validate(
        &mut self,
        open: &[Option<Value>],
        version: impl Fn(&str) -> Option<i64>,
    ) -> Result<Value> {
        let mut documents = vec![];
        for (c, doc) in self.changes.iter_mut().zip(open) {
            let mut upstream_version = Value::Null;
            c.before = if let Some(doc) = doc {
                upstream_version = json!(version(&c.uri));
                ensure!(
                    c.version.is_null() || c.version == upstream_version,
                    "stale editor version"
                );
                doc["text"]
                    .as_str()
                    .ok_or("missing editor text")?
                    .to_owned()
            } else {
                ensure!(
                    c.uri == self.source.uri || c.version.is_null(),
                    "unverified document version"
                );
                if c.uri != self.source.uri {
                    ensure!(
                        c.path.metadata()?.modified()? <= self.started,
                        "rename target changed during query"
                    );
                }
                fs::read_to_string(&c.path)?
            };
            if c.uri == self.source.uri {
                ensure!(c.before == *self.source.text, "source changed during query");
            }
            c.after = transform(&c.before, &c.edits, &self.source.encoding)?;
            documents.push(
                json!({"textDocument":{"uri":c.uri,"version":upstream_version},"edits":c.edits}),
            );
        }
        Ok(json!({"documentChanges":documents}))
    }

    pub fn publish(&self) -> Result<()> {
        let changes = &self.changes;
        let staged = changes
            .iter()
            .map(|c| Staged::create(&c.path, &c.after))
            .collect::<Result<Vec<_>>>()?;
        for (index, (c, tmp)) in changes.iter().zip(staged).enumerate() {
            if let Err(err) = c.check().and_then(|()| tmp.persist(&c.path)) {
                for previous in changes[..index].iter().rev() {
                    ensure!(
                        fs::read_to_string(&previous.path)? == previous.after,
                        "{err}. Concurrent change prevented rollback of {}",
                        previous.path.display()
                    );
                    Staged::create(&previous.path, &previous.before)?
                        .persist(&previous.path)
                        .map_err(|e| e.context("rollback failed"))?;
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_edits_and_overlap() {
        let edit = |start: u32, end: u32| json!({"range":{"start":{"line":0,"character":start},"end":{"line":0,"character":end}},"newText":"x"});
        assert_eq!(
            transform("🦀ab\r\n", &json!([edit(3, 4), edit(0, 2)]), "utf-16").unwrap(),
            "xax\r\n"
        );
        assert!(transform("abc", &json!([edit(0, 2), edit(1, 3)]), "utf-16").is_err());
    }
    #[tokio::test]
    async fn validate_before_publishing() {
        let temp = std::env::temp_dir().join(format!(
            "structured-tools-edits-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = temp.join("project");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("lib.rs");
        fs::write(&file, "abc").unwrap();
        let outside = temp.join("other.rs");
        fs::write(&outside, "def").unwrap();
        let hub = crate::mux::Hub::new(root.canonicalize().unwrap());
        let pool = Pool::new(root.canonicalize().unwrap(), hub.handle());
        let src = Source::load(&file.canonicalize().unwrap()).unwrap();
        let edit = json!({"documentChanges":[{"textDocument":{"uri":src.uri},"edits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"newText":"z"}]},
            {"textDocument":{"uri":file_uri(&outside).unwrap()},"edits":[]}]});
        assert!(
            apply(&pool, &src, edit, &json!({}), SystemTime::now(), 1)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "abc");
        hub.shutdown().await;
        let _ = fs::remove_dir_all(&temp);
    }
}
