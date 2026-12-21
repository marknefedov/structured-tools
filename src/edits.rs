use crate::{Result, lsp::*, mux::Pool, symbols, tools::*};
use serde_json::{Value as V, json};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime as Time;
type Guard = Option<tokio::sync::OwnedMutexGuard<()>>;
// A clean per-file report cannot rule out failures in untouched callers.
// A changed signature warrants a build even if the body type-checks.
fn changed_header(src: &Source, sym: &V, replacement: &str) -> bool {
    if !matches!(sym["kind"].as_u64(), Some(6 | 9 | 12)) {
        return false;
    }
    let off = |key: &str| src.encoding.offset(&src.text, &sym["range"][key]);
    let Some((a, b)) = off("start").zip(off("end")) else {
        return false;
    };
    let Some(original) = src.text.get(a..b) else {
        return false;
    };
    let delimiter = match src.language_id.as_str() {
        "go" | "rust" | "c" | "cpp" | "typescript" | "javascript" | "typescriptreact"
        | "javascriptreact" => '{',
        "python" => '\n',
        _ => return false,
    };
    fn prefix(text: &str, delimiter: char) -> &str {
        text.split_once(delimiter)
            .map_or(text, |(left, _)| left)
            .trim()
    }
    prefix(original, delimiter) != prefix(replacement, delimiter)
}

async fn check_go_delete(p: &Pool, src: &Source, sym: &V, ident: &str) -> Result<()> {
    // Implicit entry points and interface dispatch need no named callers.
    if sym["kind"] == 12 {
        let entry = ident == "init"
            || ident == "main"
                && src.text.lines().any(|line| {
                    let mut words = line.split_whitespace();
                    words.next() == Some("package") && words.next() == Some("main")
                });
        ensure!(!entry, "cannot safely delete an implicit Go entry point");
    }
    if sym["kind"] == 6 {
        let args = json!({"textDocument":{"uri":src.uri},"position":symbols::selection(sym)?});
        let links = src.request(p, "textDocument/implementation", args).await?;
        ensure!(
            links.is_null() || links.as_array().is_some_and(Vec::is_empty),
            "cannot safely delete a Go method with possible interface uses"
        );
    }
    Ok(())
}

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
        if src.language_id == "go" {
            check_go_delete(p, src, sym, ident).await?;
        }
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
    if name == "replace_symbol_body" && changed_header(src, sym, content) {
        kind = Kind::Signature(symbols::selection(sym).ok());
    }
    plan.kind = kind;
    p.apply(plan, a["feedback"] != false).await
}
fn selection(src: &Source, a: &V) -> Reply {
    let point = |key: &str, col: &str, first: bool| -> Reply {
        let n = a[key]
            .as_u64()
            .filter(|n| *n <= i32::MAX as u64)
            .ok_or("expected zero-based line numbers")?;
        let line = src
            .text
            .split('\n')
            .nth(n as usize)
            .ok_or("selection outside file")?
            .trim_end_matches('\r');
        let p = if let Some(v) = a.get(col) {
            let column = v.as_u64().ok_or("invalid column")?;
            ensure!(
                column <= line.encode_utf16().count() as u64,
                "column outside line"
            );
            let at = json!({"line":n,"character":column});
            PositionEncoding::Utf16.convert_position(&src.text, &at, src.encoding)
        } else {
            let prefix = if first {
                &line[..line.len() - line.trim_start().len()]
            } else {
                line.trim_end()
            };
            let start = src
                .encoding
                .offset(&src.text, &json!({"line":n,"character":0}))
                .ok_or("invalid line")?;
            src.encoding.position(&src.text, start + prefix.len())
        };
        p.ok_or_else(|| "invalid selection column".into())
    };
    let start = point("line", "character", true)?;
    let end = point("end_line", "end_character", false)?;
    ensure!(
        symbols::coord(&start) < symbols::coord(&end),
        "empty or reversed selection"
    );
    Ok(json!({"start":start,"end":end}))
}

// Only use edits obtained from the server for this exact selection. Do not
// accept client-supplied actions, execute commands, or apply secondary edits.
pub async fn extract(p: &Pool, src: &Source, a: &V, guard: Guard) -> Reply {
    ensure!(
        a.get("name").is_none() && a.get("new_name").is_none(),
        "server chooses the helper name, use rename_symbol after extraction"
    );
    ensure!(
        a.get("dry_run").is_none(),
        "omit preview_id to preview without writing"
    );
    let id = a
        .get("preview_id")
        .map(|_| string(a, "preview_id"))
        .transpose()?;
    let range = selection(src, a)?;
    let params = json!({"textDocument":{"uri":src.uri},"range":range,
        "context":{"diagnostics":[],"only":["refactor.extract"]}});
    let started = Time::now();
    let (data, mut version) = p
        .request(src.query("textDocument/codeAction", params, None))
        .await?;
    let mut actions = items(&data).iter().filter(|item| {
        let kind = item["kind"].as_str().unwrap_or_default();
        let title = item["title"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        item["disabled"].is_null()
            && (kind == "refactor.extract.function"
                || (kind == "refactor.extract" && title.contains("function")))
    });
    let missing = "no extract function edit for this selection. Try complete statements or inspect code_actions";
    let mut action = actions.next().ok_or(missing)?.clone();
    let unsupported = "command-only extraction is unsupported. No command executed";
    ensure!(action["command"].is_null(), "{unsupported}");
    ensure!(
        actions.next().is_none(),
        "multiple extractions, inspect code_actions"
    );
    if action["edit"].is_null() && action.get("data").is_some() {
        let original = action.clone();
        (action, version) = p
            .request(src.query("codeAction/resolve", action, None))
            .await?;
        ensure!(
            action["kind"] == original["kind"] && action["title"] == original["title"],
            "resolved action changed"
        );
    }
    ensure!(
        action["command"].is_null() && action["disabled"].is_null(),
        "{unsupported}"
    );
    ensure!(action["edit"].is_object(), "{missing}");
    let edit = action["edit"].take();
    ensure!(
        edit["changes"].is_null() || edit["documentChanges"].is_null(),
        "ambiguous workspace edit"
    );
    let mut plan = plan(p, src, edit, id.is_none(), started, version, guard)?;
    ensure!(
        plan.changes.len() == 1 && plan.changes[0].uri == src.uri,
        "extraction must edit only the source file"
    );
    ensure!(
        items(&plan.changes[0].edits)
            .iter()
            .all(|edit| edit["snippet"].is_null() && edit["insertTextFormat"].is_null()),
        "snippet edits are unsupported"
    );
    plan.kind = Kind::Extract {
        range,
        id: id.map(str::to_owned),
    };
    p.apply(plan, a["feedback"] != false).await
}

fn extraction(change: &Change, range: &V, id: Option<&str>) -> Reply {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let (before, after) = (&change.before, &change.after);
    ensure!(before != after, "no changes in extraction");
    // A freshness check, not an authorization token. A new LSP version
    // number alone is normal when a closed file has been reopened.
    let mut h = DefaultHasher::new();
    (&change.uri, range, before, after).hash(&mut h);
    let key = format!("{:016x}", h.finish());
    if let Some(id) = id {
        ensure!(id == key, "extraction changed, preview again");
        return Ok(V::Null);
    }
    let mut changes = vec![];
    let mut left = before.as_str();
    let mut right = after.as_str();
    let mut start = 1u64;
    while let (Some(a), Some(b)) = (
        left.split_inclusive('\n').next(),
        right.split_inclusive('\n').next(),
    ) {
        if a != b {
            break;
        }
        left = &left[a.len()..];
        right = &right[b.len()..];
        start += 1;
    }
    while let (Some(a), Some(b)) = (
        left.split_inclusive('\n').next_back(),
        right.split_inclusive('\n').next_back(),
    ) {
        if a != b {
            break;
        }
        left = &left[..left.len() - a.len()];
        right = &right[..right.len() - b.len()];
    }
    // gopls replaces the whole enclosing function. When the statements
    // following the selection are unchanged, show only the replacement
    // and the insertion. Hunk lines always address the original source.
    let next = range["end"]["line"].as_u64().ok_or("missing line")? + 2;
    let offset: usize = left
        .split_inclusive('\n')
        .take(next.saturating_sub(start) as usize)
        .map(str::len)
        .sum();
    let tail = &left[offset..];
    if tail.len() > 80
        && tail.ends_with('\n')
        && let Some(i) = right.find(tail)
        && (i == 0 || right[..i].ends_with('\n'))
    {
        changes.push(json!({"line":start, "before":&left[..offset], "after":&right[..i]}));
        start += left.lines().count() as u64;
        left = "";
        right = &right[i + tail.len()..];
    }
    changes.push(json!({"line":start, "before":left, "after":right}));
    let preview = json!({"preview_id":key,"changes":changes});
    ensure!(
        preview.to_string().len() <= 64 * 1024,
        "extraction preview exceeds 64 KiB, narrow the selection"
    );
    Ok(preview)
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
// This filter can only remove validated edits. Do not infer comments from
// line prefixes, which also occur in raw strings and inline expressions.
fn skip_go_comments(text: &str, edits: &mut V, enc: PositionEncoding) -> Result<usize> {
    ensure!(
        text.len() as u64 <= MAX_SOURCE_BYTES,
        "Go file exceeds 4 MiB"
    );
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let tree = parser.parse(text, None).ok_or("Go parse interrupted")?;
    let root = tree.root_node();
    ensure!(
        !root.has_error(),
        "cannot preserve comments in partially parsed Go"
    );
    let original = edits.as_array().ok_or("expected text edits")?;
    let mut code = vec![];
    for edit in original {
        let start = enc
            .offset(text, &edit["range"]["start"])
            .ok_or("invalid edit start")?;
        let end = enc
            .offset(text, &edit["range"]["end"])
            .ok_or("invalid edit end")?;
        let node = root
            .descendant_for_byte_range(start, end)
            .ok_or("missing Go syntax")?;
        if node.kind() == "comment" {
            continue;
        }
        ensure!(
            node.byte_range() == (start..end)
                && matches!(
                    node.kind(),
                    "identifier"
                        | "field_identifier"
                        | "type_identifier"
                        | "package_identifier"
                        | "label_name"
                ),
            "cannot classify Go rename as a whole identifier or comment"
        );
        code.push(edit.clone());
    }
    let skipped = original.len() - code.len();
    *edits = V::Array(code);
    Ok(skipped)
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
    // None leaves the server plan intact. Some counts skipped Go comment edits.
    pub skipped_comments: Option<usize>,
    pub at: V,
}
pub enum Kind {
    Structural,
    Signature(Option<V>),
    Extract { range: V, id: Option<String> },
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
    pub fn review(&self, root: &Path) -> Result<(Option<V>, Option<crate::audit::Audit>)> {
        match &self.kind {
            Kind::Rename(r) if r.verify => {
                let audit = self.audit(root, &r.old);
                // Fall back to a plain text scan for other languages.
                let mut review = match &audit {
                    Some(_) => crate::review::comment_edits(root, self),
                    None => crate::review::edits(root, self, &r.old),
                };
                if let Some(count) = r.skipped_comments {
                    review.get_or_insert_with(|| json!({}))["skipped_comment_edits"] = json!(count);
                }
                Ok((review, audit))
            }
            Kind::Delete(name) => {
                // Incomplete workspace indexes can return just the declaration.
                // A text match can veto a deletion, never authorize one.
                if let Some(report) = crate::review::edits(root, self, name) {
                    return Err(format!("cannot verify deletion, review possible references or incomplete scan: {report}").into());
                }
                Ok((None, None))
            }
            _ => Ok((None, None)),
        }
    }

    // Compare the text before the edit with the edits themselves.
    fn audit(&self, root: &Path, name: &str) -> Option<crate::audit::Audit> {
        let source = file_path(&self.source.uri)?;
        let mut known = crate::audit::Known::new();
        let mut overlay = std::collections::HashMap::new();
        for change in &self.changes {
            let rel = crate::rel_str(change.path.strip_prefix(root).ok()?).ok()?;
            let ranges = items(&change.edits).iter().map(|e| &e["range"]);
            crate::audit::insert(&mut known, rel.clone(), ranges);
            overlay.insert(rel, change.before.clone());
        }
        let enc = self.source.encoding;
        crate::audit::scan(root, &source, name, &known, enc, &overlay, |_| true)
    }

    pub fn validate(&mut self, open: &[Option<V>], get: impl Fn(&str) -> Option<i64>) -> Reply {
        ensure!(open.len() == self.changes.len(), "open document mismatch");
        let mut documents = vec![];
        let keep = match &self.kind {
            Kind::Rename(r) if r.skipped_comments.is_some() => Some(r),
            _ => None,
        };
        let mut skipped = 0;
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
            let enc = self.source.encoding;
            // Validate the entire original plan, even edits that might be skipped.
            c.after = transform(&c.before, &c.edits, enc, keep.or(exact))?;
            if let Some(rename) = keep {
                ensure!(
                    c.path.extension().is_some_and(|ext| ext == "go"),
                    "--keep-comments requires an all-Go rename"
                );
                let omitted = skip_go_comments(&c.before, &mut c.edits, enc)?;
                skipped += omitted;
                if items(&c.edits).is_empty() {
                    continue;
                }
                if omitted > 0 {
                    c.after = transform(&c.before, &c.edits, enc, Some(rename))?;
                }
            }
            documents.push(json!({"textDocument":{"uri":c.uri,"version":v},"edits":c.edits}));
        }
        if let Kind::Rename(rename) = &mut self.kind
            && let Some(count) = &mut rename.skipped_comments
        {
            *count = skipped;
            self.changes.retain(|c| !items(&c.edits).is_empty());
            ensure!(
                !self.changes.is_empty(),
                "no code edits after keeping comments"
            );
        }
        if let Kind::Extract { range, id } = &self.kind {
            let result = extraction(&self.changes[0], range, id.as_deref())?;
            if self.preview {
                return Ok(result);
            }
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
fn react_signature_changes() {
    let original = "function Card(props) { return <div />; }";
    let sym = json!({"kind":12, "range":{
        "start":{"line":0,"character":0},
        "end":{"line":0,"character":original.len()}
    }});
    for language in ["typescriptreact", "javascriptreact"] {
        let src = Source {
            language_id: language.into(),
            text: std::sync::Arc::new(original.into()),
            ..Source::default()
        };
        assert!(changed_header(
            &src,
            &sym,
            "function Card() { return <div />; }"
        ));
        assert!(!changed_header(
            &src,
            &sym,
            "function Card(props) { return <span />; }"
        ));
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
        skipped_comments: None,
        at: V::Null,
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

#[test]
fn extraction_preview() {
    let tail = "    unchanged();\n".repeat(12);
    let change = Change {
        before: format!("fn main() {{\n    work();\n{tail}}}\n"),
        after: format!(
            "fn main() {{\n    extracted();\n{tail}}}\nfn extracted() {{\n    work();\n}}\n"
        ),
        ..Change::default()
    };
    let range = json!({"end":{"line":1}});
    let result = extraction(&change, &range, None).unwrap();
    let hunks = items(&result["changes"]);
    assert_eq!(hunks.len(), 2);
    assert!(!result.to_string().contains("unchanged"));
    let mut lines: Vec<_> = change.before.split_inclusive('\n').collect();
    for h in hunks.iter().rev() {
        let pos = h["line"].as_u64().unwrap() as usize - 1;
        let old = h["before"].as_str().unwrap();
        let end = pos + old.lines().count();
        assert_eq!(lines[pos..end].concat(), old);
        lines.splice(pos..end, [h["after"].as_str().unwrap()]);
    }
    assert_eq!(lines.concat(), change.after);
    let id = result["preview_id"].as_str();
    assert!(extraction(&change, &json!({"end":{"line":0}}), id).is_err());
    let src = Source {
        text: std::sync::Arc::new("  🦀 + 1   \r\n".into()),
        encoding: PositionEncoding::Utf8,
        ..Source::default()
    };
    let selected = selection(&src, &json!({"line":0,"end_line":0})).unwrap();
    assert_eq!(selected["start"]["character"], 2);
    assert_eq!(selected["end"]["character"], 10);
    assert!(selection(&src, &json!({"line":0,"end_line":0,"character":3})).is_err());
}

#[test]
fn keep_go_comments_filters_the_preview_and_disk_plan_identically() {
    let code = "package p\r\n// Foo calls other.Foo\r\nfunc Foo() { /* 🦀 Foo */ Foo() }\r\n";
    let docs = "package p\n// Foo\n";
    for enc in [
        PositionEncoding::Utf8,
        PositionEncoding::Utf16,
        PositionEncoding::Utf32,
    ] {
        let changes = |uri: &str, text: &str| {
            let sites = text.match_indices("Foo").map(|(i, _)| {
                let range = json!({"start":enc.position(text,i), "end":enc.position(text,i+3)});
                json!({"range":range, "newText":"Bar"})
            });
            Change {
                uri: uri.to_string(),
                path: uri.into(),
                edits: V::Array(sites.collect()),
                ..Default::default()
            }
        };
        let open = [Some(json!({"text":code})), Some(json!({"text":docs}))];
        let mut plan = Plan {
            source: Source {
                text: std::sync::Arc::new(code.into()),
                encoding: enc,
                uri: "p.go".into(),
                ..Default::default()
            },
            changes: vec![changes("p.go", code), changes("docs.go", docs)],
            preview: true,
            guard: None,
            started: Time::now(),
            kind: Kind::Rename(Rename {
                old: "Foo".into(),
                new: "Bar".into(),
                verify: true,
                skipped_comments: Some(0),
                at: V::Null,
            }),
        };
        let payload = plan.validate(&open, |_| Some(1)).unwrap();
        assert_eq!(items(&payload["documentChanges"]).len(), 1);
        assert_eq!(plan.changes.len(), 1);
        let change = &plan.changes[0];
        assert_eq!(payload["documentChanges"][0]["edits"], change.edits);
        assert_eq!(items(&change.edits).len(), 2);
        assert_eq!(change.after, code.replace("Foo()", "Bar()"));
        assert!(matches!(
            plan.kind,
            Kind::Rename(Rename {
                skipped_comments: Some(4),
                ..
            })
        ));

        // Even a comment-only change must validate before it can be omitted.
        plan.changes = vec![changes("p.go", code), changes("docs.go", docs)];
        plan.changes[1].edits[0]["newText"] = json!("wrong");
        assert!(plan.validate(&open, |_| Some(1)).is_err());
    }
}

#[test]
fn go_comment_filter_rejects_strings_and_broken_syntax() {
    let enc = PositionEncoding::Utf16;
    for text in ["package p\nvar x = `\n// Foo\n`", "package p\nfunc Foo( {"] {
        let i = text.find("Foo").unwrap();
        let range = json!({"start":enc.position(text,i), "end":enc.position(text,i+3)});
        let mut edits = json!([{"range":range,"newText":"Bar"}]);
        assert!(skip_go_comments(text, &mut edits, enc).is_err());
    }
}
