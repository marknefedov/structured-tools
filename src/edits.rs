//! Validate an entire WorkspaceEdit before publishing any file. The broker
//! serializes mutations via an owned mutex guard held through editor completion.
use crate::{
    Result,
    lsp::{PositionEncoding, file_uri, simplified, uri_key, uri_path},
    mux::Pool,
    symbols,
    tools::Source,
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
use tokio::sync::OwnedMutexGuard;

pub async fn structural(
    pool: &Pool,
    src: &Source,
    name: &str,
    symbol: &Value,
    args: &Value,
    guard: Option<OwnedMutexGuard<()>>,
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
    apply(pool, src, edit, args, started, 0, guard).await
}

fn transform(text: &str, edits: &Value, encoding: PositionEncoding) -> Result<String> {
    let mut changes = vec![];
    for edit in edits.as_array().ok_or("expected text edits")? {
        ensure!(
            edit.get("annotationId").is_none_or(Value::is_null),
            "annotated edits require review"
        );
        let start_pos = &edit["range"]["start"];
        let end_pos = &edit["range"]["end"];
        let start = encoding
            .offset(text, start_pos)
            .ok_or("invalid edit start")?;
        let end = encoding.offset(text, end_pos).ok_or("invalid edit end")?;
        let start_coord = (start_pos["line"].as_u64(), start_pos["character"].as_u64());
        let end_coord = (end_pos["line"].as_u64(), end_pos["character"].as_u64());
        ensure!(start <= end && start_coord <= end_coord, "reversed edit");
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
    pub guard: Option<OwnedMutexGuard<()>>,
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
            simplified(&self.path).display()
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
    guard: Option<OwnedMutexGuard<()>>,
) -> Result<Value> {
    let preview = args["dry_run"] == true;
    apply_with_preview(pool, src, edit, preview, started, version, guard).await
}

fn collect_changes(root: &Path, src: &Source, edit: &Value, version: i64) -> Result<Vec<Change>> {
    let mut files = vec![];
    let doc_changes = edit.get("documentChanges").filter(|v| !v.is_null());
    let plain_changes = edit.get("changes").filter(|v| !v.is_null());
    if let Some(raw) = doc_changes {
        let changes = raw.as_array().ok_or("expected documentChanges array")?;
        for change in changes {
            ensure!(
                change.get("kind").is_none_or(Value::is_null),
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
    } else if let Some(raw) = plain_changes {
        let changes = raw.as_object().ok_or("expected changes object")?;
        for (uri, edits) in changes {
            files.push((uri.as_str(), edits, Value::Null));
        }
    } else {
        return Err("no workspace edit returned".into());
    }
    ensure!(!files.is_empty(), "no files to edit");
    let mut paths = HashSet::new();
    let mut changes = vec![];
    for (uri, edits, doc_version) in files {
        let path = uri_path(root, uri)?;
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
    Ok(changes)
}

pub async fn apply_with_preview(
    pool: &Pool,
    src: &Source,
    edit: Value,
    preview: bool,
    started: SystemTime,
    version: i64,
    guard: Option<OwnedMutexGuard<()>>,
) -> Result<Value> {
    let changes = collect_changes(&pool.root, src, &edit, version)?;
    pool.apply(Plan {
        source: src.clone(),
        changes,
        started,
        preview,
        guard,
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
            c.after = transform(&c.before, &c.edits, self.source.encoding)?;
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
                let rollback_errs = rollback(&changes[..index]);
                if !rollback_errs.is_empty() {
                    return Err(
                        format!("{err}; rollback issues: {}", rollback_errs.join("; ")).into(),
                    );
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

fn rollback(applied: &[Change]) -> Vec<String> {
    let mut errs = vec![];
    for previous in applied.iter().rev() {
        match fs::read_to_string(&previous.path) {
            Ok(current) if current == previous.after => {
                if let Err(e) = Staged::create(&previous.path, &previous.before)
                    .and_then(|s| s.persist(&previous.path))
                {
                    errs.push(format!("{}: {e}", simplified(&previous.path).display()));
                }
            }
            Ok(_) => errs.push(format!(
                "{}: concurrent change prevented rollback",
                simplified(&previous.path).display()
            )),
            Err(e) => errs.push(format!("{}: {e}", simplified(&previous.path).display())),
        }
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Env, Registry};
    use std::time::UNIX_EPOCH;

    #[test]
    fn unicode_edits_and_overlap() {
        let edit = |start: u32, end: u32| json!({"range":{"start":{"line":0,"character":start},"end":{"line":0,"character":end}},"newText":"x"});
        assert_eq!(
            transform(
                "🦀ab\r\n",
                &json!([edit(3, 4), edit(0, 2)]),
                PositionEncoding::Utf16
            )
            .unwrap(),
            "xax\r\n"
        );
        assert!(
            transform(
                "abc",
                &json!([edit(0, 2), edit(1, 3)]),
                PositionEncoding::Utf16
            )
            .is_err()
        );
    }

    #[test]
    fn transform_clamps_past_eol_accepts_exclusive_eof_and_rejects_invalid() {
        // Past-EOL character: u32::MAX clamps before \r\n and at EOF without trailing \n.
        assert_eq!(
            transform(
                "abc\r\ndef",
                &json!([{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":u32::MAX}},"newText":"Z"}]),
                PositionEncoding::Utf16
            )
            .unwrap(),
            "aZ\r\ndef"
        );
        assert_eq!(
            transform(
                "abc\ndef",
                &json!([{"range":{"start":{"line":1,"character":1},"end":{"line":1,"character":u32::MAX}},"newText":"W"}]),
                PositionEncoding::Utf16
            )
            .unwrap(),
            "abc\ndW"
        );
        // Exclusive EOF {line: line_count, character: 0} without trailing \n.
        assert_eq!(
            transform(
                "abc\ndef",
                &json!([{"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},"newText":"replaced"}]),
                PositionEncoding::Utf16
            )
            .unwrap(),
            "replaced"
        );
        // Mid-surrogate-pair (UTF-16) and mid-UTF-8-char offsets must be rejected.
        assert!(
            transform(
                "🦀a",
                &json!([{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2}},"newText":"x"}]),
                PositionEncoding::Utf16
            )
            .is_err()
        );
        assert!(
            transform(
                "🦀a",
                &json!([{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":4}},"newText":"x"}]),
                PositionEncoding::Utf8
            )
            .is_err()
        );
        // Inverted ranges must be rejected, including past-EOL and EOF-to-EOL inversions.
        for bad_range in [
            json!({"start":{"line":0,"character":2},"end":{"line":0,"character":1}}),
            json!({"start":{"line":0,"character":10},"end":{"line":0,"character":5}}),
            json!({"start":{"line":1,"character":0},"end":{"line":0,"character":3}}),
            json!({"start":{"line":5,"character":0},"end":{"line":5,"character":1}}),
        ] {
            assert!(
                transform(
                    "abc",
                    &json!([{"range":bad_range,"newText":"x"}]),
                    PositionEncoding::Utf16
                )
                .is_err(),
                "{bad_range}"
            );
        }
    }

    #[test]
    fn workspace_edit_handles_null_and_prefers_document_changes() {
        let temp = std::env::temp_dir().join(format!(
            "structured-tools-edit-fields-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let root = temp.canonicalize().unwrap();
        let file = root.join("lib.rs");
        fs::write(&file, "abc").unwrap();
        let src = Source::load(&file.canonicalize().unwrap()).unwrap();
        let r = json!({"start":{"line":0,"character":0},"end":{"line":0,"character":3}});

        // {"changes": null, "documentChanges": [...]}
        let with_null_changes = json!({
            "changes": null,
            "documentChanges": [{"textDocument": {"uri": src.uri, "version": 1}, "edits": [{"range": r, "newText": "from_doc"}]}]
        });
        let changes = collect_changes(&root, &src, &with_null_changes, 1).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].edits[0]["newText"], "from_doc");

        // {"documentChanges": null, "changes": {...}}
        let with_null_doc_changes = json!({
            "documentChanges": null,
            "changes": {(src.uri.clone()): [{"range": r, "newText": "from_changes"}]}
        });
        let changes = collect_changes(&root, &src, &with_null_doc_changes, 1).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].edits[0]["newText"], "from_changes");

        // Both populated: prefer documentChanges per LSP 3.17.
        let both = json!({
            "changes": {(src.uri.clone()): [{"range": r, "newText": "from_changes"}]},
            "documentChanges": [{"textDocument": {"uri": src.uri, "version": 1}, "edits": [{"range": r, "newText": "from_doc"}]}]
        });
        let changes = collect_changes(&root, &src, &both, 1).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].edits[0]["newText"], "from_doc");

        // Both null: rejected as no workspace edit returned.
        let both_null = json!({"changes": null, "documentChanges": null});
        assert!(collect_changes(&root, &src, &both_null, 1).is_err());

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn rollback_continues_past_concurrent_change() {
        let temp = std::env::temp_dir().join(format!(
            "structured-tools-rollback-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let temp = temp.canonicalize().unwrap();
        let a = temp.join("a.rs");
        let b = temp.join("b.rs");
        let c = temp.join("c.rs");
        fs::write(&a, "a_before").unwrap();
        fs::write(&b, "b_before").unwrap();
        fs::write(&c, "c_before").unwrap();

        let plan = Plan {
            source: Source {
                server_name: "test".into(),
                language_id: "rust".into(),
                uri: file_uri(&a).unwrap(),
                text: std::sync::Arc::new("a_before".into()),
                group: 0,
                revision: 0,
                encoding: PositionEncoding::Utf16,
            },
            changes: vec![
                Change {
                    uri: file_uri(&a).unwrap(),
                    edits: json!([]),
                    version: Value::Null,
                    path: a.clone(),
                    before: "a_before".into(),
                    after: "a_after".into(),
                },
                Change {
                    uri: file_uri(&b).unwrap(),
                    edits: json!([]),
                    version: Value::Null,
                    path: b.clone(),
                    before: "b_before".into(),
                    after: "b_after".into(),
                },
                Change {
                    uri: file_uri(&c).unwrap(),
                    edits: json!([]),
                    version: Value::Null,
                    path: c.clone(),
                    before: "c_stale".into(),
                    after: "c_after".into(),
                },
            ],
            preview: false,
            guard: None,
            started: SystemTime::now(),
        };
        let err = plan.publish().unwrap_err();
        assert!(err.to_string().contains("changed during edit"), "{err}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "a_before");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b_before");
        assert_eq!(fs::read_to_string(&c).unwrap(), "c_before");

        // Concurrent modification to `b` must be reported while `a` still rolls back.
        fs::write(&a, "a_after").unwrap();
        fs::write(&b, "b_concurrent").unwrap();
        let errs = rollback(&plan.changes[..2]);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].contains("concurrent change prevented rollback"),
            "{errs:?}"
        );
        assert_eq!(fs::read_to_string(&a).unwrap(), "a_before");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b_concurrent");
        let _ = fs::remove_dir_all(&temp);
    }

    #[tokio::test]
    async fn validate_before_publishing() {
        let temp = std::env::temp_dir().join(format!(
            "structured-tools-edits-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = temp.join("project");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("lib.rs");
        fs::write(&file, "abc").unwrap();
        let outside = temp.join("other.rs");
        fs::write(&outside, "def").unwrap();
        let canon_root = root.canonicalize().unwrap();
        let reg = Registry::load_with_env(&canon_root, Env::default()).unwrap();
        let hub = crate::mux::Hub::new(canon_root.clone(), reg);
        let pool = Pool::new(canon_root, hub.handle());
        let src = Source::load(&file.canonicalize().unwrap()).unwrap();
        let edit = json!({"documentChanges":[{"textDocument":{"uri":src.uri},"edits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"newText":"z"}]},
            {"textDocument":{"uri":file_uri(&outside).unwrap()},"edits":[]}]});
        assert!(
            apply(&pool, &src, edit, &json!({}), SystemTime::now(), 1, None)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "abc");
        hub.shutdown().await;
        let _ = fs::remove_dir_all(&temp);
    }
}
