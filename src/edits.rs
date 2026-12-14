use crate::{Result, lsp::*, mux::Pool, symbols, tools::*};
use serde_json::{Value as V, json};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime as Time;
type Guard = Option<tokio::sync::OwnedMutexGuard<()>>;
pub async fn structural(p: &Pool, src: &Source, name: &str, sym: &V, a: &V, lock: Guard) -> Reply {
    let mut range = sym["range"].clone();
    ensure!(range["start"] != range["end"], "empty symbol range");
    if let Some(uri) = sym["uri"].as_str() {
        let key = file_uri(&uri_path(&p.root, uri)?)?;
        ensure!(key == src.uri, "symbol belongs to another file");
    }
    let started = Time::now();
    let mut kind = Kind::Structural;
    let content = if name == "safe_delete_symbol" {
        let selection = &sym["selectionRange"];
        let named = symbols::contains(&range, selection);
        ensure!(named, "safe deletion requires an explicit name range");
        let params = json!({"textDocument":{"uri":src.uri},"position":symbols::selection(sym)?,
            "context":{"includeDeclaration":true}});
        let refs = src.request(p, "textDocument/references", params).await?;
        let mut declaration = false;
        let error = "server could not verify references";
        for r in refs.as_array().ok_or(error)? {
            let local = r["uri"].as_str().is_some_and(|u| uri_key(u) == src.uri);
            let inside = local && symbols::contains(&range, &r["range"]);
            ensure!(inside, "symbol is still referenced at {r}");
            declaration |= symbols::intersects(selection, &r["range"]);
        }
        ensure!(declaration, "server did not confirm the declaration");
        let offset = |key: &str| src.encoding.offset(&src.text, &selection[key]);
        let ident = offset("start")
            .zip(offset("end"))
            .and_then(|(start, end)| src.text.get(start..end))
            .ok_or("invalid deletion selection")?;
        kind = Kind::Delete(ident.to_owned());
        ""
    } else {
        match name {
            "insert_before_symbol" => range["end"] = range["start"].clone(),
            "insert_after_symbol" => range["start"] = range["end"].clone(),
            _ => (),
        }
        string(a, "content")?
    };
    let edit = json!({"changes":{(src.uri.clone()):[{"range":range,"newText":content}]}});
    let mut plan = plan(p, src, edit, a["dry_run"] == true, started, 0, lock)?;
    plan.kind = kind;
    p.apply(plan).await
}
fn transform(
    text: &str,
    edits: &V,
    enc: PositionEncoding,
    exact: Option<&Rename>,
) -> Result<String> {
    let mut changes = vec![];
    for e in edits.as_array().ok_or("expected text edits")? {
        let plain = e["annotationId"].is_null();
        ensure!(plain, "annotated edits require review");
        let (a, b) = (&e["range"]["start"], &e["range"]["end"]);
        let start = enc.offset(text, a).ok_or("invalid edit start")?;
        let end = enc.offset(text, b).ok_or("invalid edit end")?;
        let ordered = symbols::coord(a) <= symbols::coord(b);
        ensure!(ordered && start <= end, "reversed edit");
        let new = e["newText"].as_str().ok_or("missing newText")?;
        if let Some(rename) = exact {
            let word = |c: char| c == '_' || c.is_alphanumeric();
            let matches = !rename.old.is_empty()
                && text[start..end] == rename.old
                && new == rename.new
                && !text[..start].ends_with(word)
                && !text[end..].starts_with(word);
            ensure!(matches, "unverified gopls rename range");
        }
        changes.push((start, end, new));
    }
    changes.sort_by_key(|&(a, b, _)| (a, b));
    let (mut out, mut off) = (String::new(), 0);
    for (a, b, new) in changes {
        ensure!(a >= off, "overlapping edits");
        out.push_str(&text[off..a]);
        out.push_str(new);
        off = b;
    }
    out.push_str(&text[off..]);
    Ok(out)
}
struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}
impl TempFile {
    fn create(path: &Path, text: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let perms = path.metadata()?.permissions();
        let pid = std::process::id();
        let mut opts = File::options();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = path.with_file_name(format!(".structured-tools-{pid}-{id}.tmp"));
            let mut file = match opts.open(&name) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                result => result?,
            };
            let tmp = Self(name);
            file.write_all(text.as_bytes())?;
            file.set_permissions(perms)?;
            file.sync_all()?;
            return Ok(tmp);
        }
    }
    fn persist(mut self, path: &Path) -> Result<()> {
        fs::rename(&self.0, path)?;
        self.0.clear();
        Ok(())
    }
}
type FileEdit = (PathBuf, String, String);
pub struct Staged(Vec<(FileEdit, TempFile)>);
pub type StagedEdit = Staged;
fn replace((path, before, after): &FileEdit, tmp: Option<TempFile>) -> Result<()> {
    if let Some(file) = tmp {
        let display = disp(path);
        let valid = path.canonicalize()? == *path && fs::read_to_string(path)? == *before;
        ensure!(valid, "{display} changed during edit");
        file.persist(path)
    } else {
        let unchanged = fs::read_to_string(path)? == *after;
        ensure!(unchanged, "concurrent change prevented rollback");
        TempFile::create(path, before)?.persist(path)
    }
}
impl Staged {
    pub fn commit(self) -> Result<()> {
        let mut applied = vec![];
        for (edit, tmp) in self.0 {
            if let Err(err) = replace(&edit, Some(tmp)) {
                let mut errors = vec![];
                for f in applied.iter().rev() {
                    if let Err(e) = replace(f, None) {
                        errors.push(format!("{}: {e}", disp(&f.0)));
                    }
                }
                let issues = errors.join("; ");
                ensure!(issues.is_empty(), "{err}; rollback issues: {issues}");
                return Err(err);
            }
            applied.push(edit);
        }
        Ok(())
    }
}
pub struct Rename {
    pub old: String,
    pub new: String,
    pub verify: bool,
}
pub enum Kind {
    Structural,
    Delete(String),
    Rename(Rename),
}
pub struct Plan {
    pub source: Source,
    pub changes: Vec<Change>,
    pub preview: bool,
    pub kind: Kind,
    pub guard: Guard,
    pub started: Time,
}
#[derive(Default)]
pub struct Change {
    pub uri: String,
    pub edits: V,
    pub version: V,
    pub path: PathBuf,
    pub before: String,
    pub after: String,
}
pub fn plan(p: &Pool, src: &Source, ws: V, dry: bool, at: Time, v: i64, g: Guard) -> Result<Plan> {
    let (mut paths, mut changes) = (HashSet::new(), vec![]);
    let mut add = |uri: &str, edits: V, version: V| -> Result<()> {
        let path = uri_path(&p.root, uri)?;
        let unique = paths.insert(path.clone());
        ensure!(unique, "multiple edits for the same file");
        changes.push(Change {
            uri: file_uri(&path)?,
            path,
            edits,
            version,
            ..Change::default()
        });
        Ok(())
    };
    match (&ws["documentChanges"], &ws["changes"]) {
        (V::Null, V::Null) => return Err("no workspace edit returned".into()),
        (V::Null, raw) => {
            for (uri, edits) in raw.as_object().ok_or("expected changes object")? {
                add(uri, edits.clone(), V::Null)?;
            }
        }
        (raw, _) => {
            for c in raw.as_array().ok_or("expected documentChanges array")? {
                ensure!(c["kind"].is_null(), "resource operations are unsupported");
                let doc = &c["textDocument"];
                let uri = doc["uri"].as_str().ok_or("missing edit URI")?;
                let version = &doc["version"];
                let verified = uri_key(uri) != src.uri || version.is_null() || *version == v;
                ensure!(verified, "unverified document version");
                add(uri, c["edits"].clone(), version.clone())?;
            }
        }
    }
    ensure!(!changes.is_empty(), "no files to edit");
    Ok(Plan {
        kind: Kind::Structural,
        source: src.clone(),
        changes,
        started: at,
        preview: dry,
        guard: g,
    })
}
impl Plan {
    pub fn review(&self, root: &Path) -> Result<Option<V>> {
        match &self.kind {
            Kind::Rename(r) if r.verify => Ok(crate::review::edits(root, self, &r.old)),
            Kind::Delete(name) => {
                // Incomplete workspace indexes can return just the declaration.
                // A text match can veto a deletion, never authorize one.
                if let Some(report) = crate::review::edits(root, self, name) {
                    return Err(format!("cannot verify deletion, review possible references or incomplete scan: {report}").into());
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub fn validate(&mut self, open: &[Option<V>], get: impl Fn(&str) -> Option<i64>) -> Reply {
        ensure!(open.len() == self.changes.len(), "open document mismatch");
        let mut documents = vec![];
        for (c, doc) in self.changes.iter_mut().zip(open) {
            let source = c.uri == self.source.uri;
            let mut v = V::Null;
            let mut exact = None;
            c.before = if let Some(doc) = doc {
                v = json!(get(&c.uri));
                let valid = c.version.is_null() || c.version == v;
                ensure!(valid, "stale editor version");
                doc["text"].as_str().ok_or("missing editor text")?.into()
            } else {
                if !source {
                    // gopls sends version 0 for closed files. Only accept
                    // literal identifier replacements on a fresh snapshot.
                    if self.source.server_name == "gopls"
                        && c.version == 0
                        && c.path.extension().is_some_and(|ext| ext == "go")
                        && let Kind::Rename(rename) = &self.kind
                    {
                        exact = Some(rename);
                    }
                    ensure!(
                        c.version.is_null() || exact.is_some(),
                        "unverified document version"
                    );
                    let fresh = c.path.metadata()?.modified()? <= self.started;
                    ensure!(fresh, "rename target changed during query");
                }
                fs::read_to_string(&c.path)?
            };
            let current = !source || c.before == *self.source.text;
            ensure!(current, "source changed during query");
            c.after = transform(&c.before, &c.edits, self.source.encoding, exact)?;
            documents.push(json!({"textDocument":{"uri":c.uri,"version":v},"edits":c.edits}));
        }
        Ok(json!({"documentChanges":documents}))
    }
    pub fn stage(&self) -> Result<StagedEdit> {
        let mut staged = vec![];
        for c in &self.changes {
            let file = (c.path.clone(), c.before.clone(), c.after.clone());
            staged.push((file, TempFile::create(&c.path, &c.after)?));
        }
        Ok(Staged(staged))
    }
    #[cfg(test)]
    pub fn publish(&self) -> Result<()> {
        self.stage()?.commit()
    }
}
#[test]
fn edit_validation() {
    let edit = |a, b| json!({"range":{"start":{"line":0,"character":a},"end":{"line":0,"character":b}},"newText":"x"});
    let apply = |edits| transform("🦀ab\r\n", &edits, PositionEncoding::Utf16, None);
    assert_eq!(apply(json!([edit(3, 4), edit(0, 2)])).unwrap(), "xax\r\n");
    assert!(apply(json!([edit(0, 3), edit(2, 4)])).is_err());
    assert!(apply(json!([edit(10, 5)])).is_err());
    let rename = Rename {
        old: "foo".into(),
        new: "x".into(),
        verify: false,
    };
    let exact =
        |text, edit: V| transform(text, &json!([edit]), PositionEncoding::Utf16, Some(&rename));
    assert_eq!(exact("foo()", edit(0, 3)).unwrap(), "x()");
    assert!(exact("foobar()", edit(0, 3)).is_err());
    assert!(exact("bar()", edit(0, 3)).is_err());
    let mut wrong = edit(0, 3);
    wrong["newText"] = json!("y");
    assert!(exact("foo()", wrong).is_err());
    let mut annotated = edit(0, 2);
    annotated["annotationId"] = json!("a");
    assert!(apply(json!([annotated])).is_err());
}
