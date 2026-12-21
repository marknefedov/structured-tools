use crate::{Result, edits, lsp::*, mux::Pool, symbols};
use serde_json::{Value as V, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use symbols::coord;
type Key = &'static str;
type Timeout = Option<Duration>;
pub(crate) type Reply = Result<V>;
const MUT: u8 = 1;
const DEST: u8 = 2;
const DRY: u8 = 4;
const RW_EDIT: u8 = MUT | DRY;
const RW_DEST: u8 = RW_EDIT | DEST;
type Spec = (Key, Key, u8, Key, &'static [Key]);
macro_rules! catalog {
    ($($name:ident($($arg:ident),*): $method:literal, $flags:expr, $desc:literal;)+) => {
        const TOOLS: &[Spec] = &[$((stringify!($name), $method, $flags, $desc, &[$(stringify!($arg)),*])),+];
    };
}
catalog! {
    status(): "", 0, "List connected projects. Pass 'path' or 'root' for one project's broker PID, language servers, attached editors, position encodings, and available servers.";
    restart_language_server(): "", MUT, "Restart a headless language server. Requires 'path' or 'server'. Refused while an editor is attached.";
    symbols(path): "textDocument/documentSymbol", 0, "List the file's symbol hierarchy and ranges.";
    read_symbol(path, name): "textDocument/documentSymbol", 0, "Read source. Context adds callers, callees and diagnostics. Full adds metadata.";
    find_symbol(query): "workspace/symbol", 0, "Find symbols in a workspace or file.";
    definition(path): "textDocument/definition", 0, "Locate a definition.";
    references(path): "textDocument/references", 0, "Active-build references. Occurrences repeat lines per start. Sites add byte columns and text. Usage omits declarations and splits call-like syntax. usage_source adds other_sites for non-call lines. Impact samples uses and tests.";
    referencing_symbols(path): "textDocument/references", 0, "Uses excluding declaration as path:line enclosing/name. Full adds metadata.";
    implementations(path): "textDocument/implementation", 0, "Find implementations. Compact groups lines by file.";
    hover(path): "textDocument/hover", 0, "Get types and documentation.";
    type_definition(path): "textDocument/typeDefinition", 0, "Locate a type definition.";
    document_highlights(path): "textDocument/documentHighlight", 0, "Find file-local highlights with optional read/write kinds.";
    signature_help(path): "textDocument/signatureHelp", 0, "Get signatures at a call site.";
    code_actions(path): "textDocument/codeAction", 0, "List available actions at a range or position across applicable servers. Does not execute commands.";
    type_hierarchy(path): "textDocument/prepareTypeHierarchy", 0, "Get direct supertypes and/or subtypes.";
    incoming_calls(path): "textDocument/prepareCallHierarchy", 0, "Direct call lines by file, active build. Batch names per file for declarations and checked calls. Full requires one target.";
    outgoing_calls(path): "textDocument/prepareCallHierarchy", 0, "Find direct callees.";
    diagnostics(path): "textDocument/diagnostic", 0, "Check a file or symbol across servers.";
    extract_function(path, line, end_line): "textDocument/codeAction", MUT | DEST, "Preview Extract Function. Repeat with preview_id to apply. Use rename_symbol for the generated name.";
    rename_preview(path, new_name): "textDocument/rename", 0, "Preview a validated workspace rename without writing.";
    rename_symbol(path, new_name): "textDocument/rename", RW_DEST, "Rename across files. The audit accounts for every other same-spelled match. Full lists changed files.";
    replace_symbol_body(path, name, content): "", RW_DEST, "Replace a complete symbol definition including its signature.";
    insert_before_symbol(path, name, content): "", RW_EDIT, "Insert literal content immediately before the symbol range. Include whitespace.";
    insert_after_symbol(path, name, content): "", RW_EDIT, "Insert literal content immediately after the symbol range. Include whitespace.";
    safe_delete_symbol(path, name): "textDocument/references", RW_DEST, "Delete only when references and a bounded text scan find no outside uses.";
}
fn spec(name: &str) -> Option<&'static Spec> {
    TOOLS.iter().find(|t| t.0 == name)
}
pub fn known(name: &str) -> bool {
    spec(name).is_some()
}
pub fn mutating(name: &str) -> bool {
    spec(name).is_some_and(|t| t.2 & MUT != 0)
}
pub fn is_dry_run(call: &V) -> bool {
    let name = call["name"].as_str().unwrap_or_default();
    if name == "extract_function" {
        return call["arguments"].get("preview_id").is_none();
    }
    call["arguments"]["dry_run"] == true && spec(name).is_some_and(|t| t.2 & DRY != 0)
}
// A dynamic catalog is local to one stdio connection. Never dispatch writes
// through the loader: clients must see and authorize the named operation.
const CORE: &[Key] = &[
    "find_symbol",
    "read_symbol",
    "incoming_calls",
    "references",
    "diagnostics",
    "rename_symbol",
];
#[derive(Default)]
pub struct Catalog {
    extra: Option<std::collections::BTreeSet<Key>>,
}
impl Catalog {
    pub fn new(agent: bool) -> Self {
        Self {
            extra: agent.then(Default::default),
        }
    }
    pub fn dynamic(&self) -> bool {
        self.extra.is_some()
    }
    pub fn visible(&self, name: &str) -> bool {
        known(name)
            && self
                .extra
                .as_ref()
                .is_none_or(|set| CORE.contains(&name) || set.contains(name))
    }
    pub fn load(&mut self, args: &V) -> Result<bool> {
        let name = string(args, "tool")?;
        let spec = spec(name).ok_or("unknown tool")?;
        let set = self.extra.as_mut().ok_or("static catalog")?;
        Ok(!CORE.contains(&name) && set.insert(spec.0))
    }
    pub fn list(&self) -> Vec<V> {
        let mut list: Vec<_> = TOOLS
            .iter()
            .copied()
            .filter(|t| self.visible(t.0))
            .map(schema)
            .collect();
        if self.dynamic() {
            let names: Vec<_> = TOOLS
                .iter()
                .map(|t| t.0)
                .filter(|n| !CORE.contains(n))
                .collect();
            list.push(json!({"name":"load_tool",
                "description":"Load schema, refresh tools/list, then call by name.",
                "inputSchema":{"type":"object","additionalProperties":false,"required":["tool"],
                    "properties":{"tool":{"type":"string","enum":names}}},
                "annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true}}));
        }
        list
    }
}
fn default_format(name: &str) -> Option<Key> {
    match name {
        "read_symbol" | "referencing_symbols" | "incoming_calls" | "rename_symbol" => {
            Some("compact")
        }
        "implementations" => Some("full"),
        _ => None,
    }
}
fn reference_format(args: &V) -> Result<&str> {
    let batch = args.get("names").is_some();
    let Some(format) = args.get("format") else {
        return Ok(if batch { "occurrences" } else { "full" });
    };
    match format.as_str() {
        Some(f @ ("sites" | "occurrences" | "usage" | "usage_source" | "impact")) => Ok(f),
        // For this binary's own commands. Left out of the schema.
        Some("lines") if !batch => Ok(if args["_scope"] == true { "lines_scope" } else { "lines" }),
        Some(f @ ("compact" | "full")) if !batch => Ok(f),
        _ if batch => Err(
            "reference batches require occurrences, sites, usage, usage_source or impact".into(),
        ),
        _ => Err(
            "expected format compact, full, occurrences, sites, usage, usage_source or impact"
                .into(),
        ),
    }
}
pub fn compact_output(name: &str, args: &V) -> Result<bool> {
    if name == "references" {
        return Ok(reference_format(args)? == "compact");
    }
    let Some(format) = args.get("format") else {
        return Ok(default_format(name) == Some("compact"));
    };
    ensure!(
        default_format(name).is_some(),
        "{name} does not support format"
    );
    match format.as_str() {
        Some("compact") => Ok(true),
        Some("full") => Ok(false),
        _ => Err("expected format to be 'compact' or 'full'".into()),
    }
}
pub(crate) fn items(v: &V) -> &[V] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn supports_feedback(name: &str, flags: u8) -> bool {
    flags & DRY != 0 || name == "extract_function"
}
fn schema((name, _, flags, desc, req): Spec) -> V {
    let text = |d: &str| json!({"type":"string","minLength":1,"description":d});
    let num = |d: &str| json!({"type":"integer","minimum":0,"description":d});
    let mut p = match name {
        "status" => json!({
            "include_available":{"type":"boolean","default":true,"description":"Include discovered available servers in single-project status output (default true)."}}),
        "restart_language_server" => json!({
            "path":text("File path (absolute recommended, or relative to project root). Required unless 'server' is provided."),
            "server":text("Language server name (call status to see available servers). Required unless 'path' is provided.")}),
        "find_symbol" => json!({
            "query":text("Substring or symbol path query."),
            "scope":{"type":"string","enum":["file","workspace"],"default":"workspace"},
            "kinds":{"type":"array","items":{"anyOf":[{"type":"integer","minimum":1,"maximum":26},{"type":"string"}]},"description":"LSP SymbolKind names or numbers."},
            "depth":{"type":"integer","minimum":0,"maximum":32,"description":"Child levels."},
            "include_body":{"type":"boolean"},
            "limit":{"type":"integer","minimum":1,"maximum":500,"default":100}}),
        "extract_function" => json!({
            "line":num("First line, zero-based."),
            "end_line":num("Last line, zero-based and inclusive for whole lines."),
            "character":num("Optional UTF-16 start column."),
            "end_character":num("Optional UTF-16 end column, exclusive."),
            "preview_id":text("From a previous preview. Omit to preview without writing.")
        }),
        "symbols" => json!({}),
        "diagnostics" => json!({
            "name":text("Filter by symbol name or path."),
            "changed":{"type":"array","maxItems":16,"items":{"type":"string","minLength":1},"description":"Edited files relative to the project root."},
            "fresh":{"type":"boolean","description":"Wait for new push diagnostics after disk edits."}}),
        "read_symbol" => json!({
            "name":{"description":"Name or parent/child path. Batch in order without context.",
            "oneOf":[{"type":"string","minLength":1},{"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,
                "items":{"type":"string","minLength":1}}]},
            "context":{"type":"boolean"}}),
        _ if req.contains(&"name") => json!({
            "name":text("Unique symbol name or parent/child path (prefix / for full path).")}),
        _ => json!({
            "name":text("Name or parent/child, or use coordinates."),
            "line":num("Zero-based line."),
            "character":num("Zero-based UTF-16 column.")}),
    };
    let plain = json!({"type":"string","minLength":1});
    p["root"] = plain.clone();
    if name != "restart_language_server" {
        p["path"] = plain.clone();
        if name != "status" {
            p["server"] = plain.clone();
        }
    }
    if let Some(default) = default_format(name) {
        p["format"] = json!({"type":"string","enum":["compact","full"],"default":default});
    }
    if matches!(name, "references" | "incoming_calls") {
        let limit = if name == "references" { 16 } else { 32 };
        p["names"] = json!({"type":"array","minItems":1,"maxItems":limit,"uniqueItems":true,
            "items":{"type":"string","minLength":1},"description":"Replaces name or coordinates."});
        p["within"] = text("Directory relative to root, recursive.");
        p["exclude_tests"] = json!({"type":"boolean"});
    }
    if name == "references" {
        // The default depends on whether the caller supplied a batch.
        // A single schema default can make clients send full for names.
        p["format"] = json!({"type":"string","enum":[
            "compact",
            "full",
            "occurrences",
            "sites",
            "usage",
            "usage_source",
            "impact"
        ]});
        p["coverage"] = json!({"type":"boolean","description":"Wrap results with server, root and reported indexing state."});
        p["audit"] = json!({"type":"boolean","description":"With usage or sites, account for every other same-spelled match."});
        p["names"]["description"] =
            json!("Instead of name or coordinates. Defaults to occurrences. No full or compact.");
    }
    if name == "incoming_calls" {
        p["summary"] =
            json!({"type":"boolean","description":"With names, count distinct lines and files."});
    }
    if matches!(name, "rename_symbol" | "rename_preview" | "incoming_calls") {
        p["verify"] = json!({"type":"boolean","default":true,"description":"Cross-check disk and flag discrepancies."});
    }
    if req.contains(&"content") {
        p["content"] = text("Literal replacement or inserted text.");
    }
    if req.contains(&"new_name") {
        p["new_name"] = plain;
    }
    if name == "type_hierarchy" {
        p["direction"] = json!({"type":"string","enum":["both","supertypes","subtypes"],"default":"both","description":"Hierarchy traversal direction."});
    }
    if name == "code_actions" {
        p["end_line"] = num("Optional range end line (zero-based).");
        p["end_character"] = num("Optional range end UTF-16 column (zero-based).");
        p["diagnostics"] = json!({"type":"array","items":{"type":"object"},"description":"Optional diagnostics at this range from the diagnostics tool."});
        p["only"] = json!({"type":"array","items":{"type":"string","minLength":1},"description":"Optional CodeActionKind filters (e.g. quickfix, refactor)."});
    }
    if supports_feedback(name, flags) {
        p["feedback"] = json!({"type":"boolean","default":true,"description":"Report new diagnostics after applying."});
    }
    if flags & DRY != 0 {
        p["dry_run"] = json!({"type":"boolean","description":"Return the validated WorkspaceEdit without modifying files."});
    }
    let ro = flags & MUT == 0;
    json!({"name":name,"description":desc,
        "inputSchema":{"type":"object","additionalProperties":false,"properties":p,"required":req},
        "annotations":{"readOnlyHint":ro,"destructiveHint":flags&DEST!=0,"idempotentHint":ro}})
}
#[derive(Clone, Default)]
pub struct Source {
    pub server_name: String,
    pub language_id: String,
    pub uri: String,
    pub text: Arc<String>,
    pub group: u64,
    pub revision: u64,
    pub encoding: PositionEncoding,
    pub deadline: Option<Instant>,
}
pub struct Query {
    pub method: &'static str,
    pub params: V,
    pub source: Source,
    pub timeout: Timeout,
    pub fresh_diagnostics: bool,
    pub diagnostics_since: Option<u64>,
}
impl Source {
    #[cfg(test)]
    pub fn load(path: &Path) -> Result<Self> {
        let language_id = crate::registry::Registry::load(path.parent().unwrap_or(path))
            .map(|r| r.fallback_language_id(path))
            .unwrap_or_else(|_| "plaintext".into());
        Ok(Self {
            server_name: "test".into(),
            language_id,
            uri: crate::lsp::file_uri(path)?,
            text: Arc::new(std::fs::read_to_string(path)?),
            ..Self::default()
        })
    }
    pub async fn request(&self, pool: &Pool, method: &'static str, params: V) -> Reply {
        self.request_with_timeout(pool, method, params, None).await
    }
    pub async fn request_with_timeout(&self, p: &Pool, m: Key, args: V, t: Timeout) -> Reply {
        Ok(p.request(self.query(m, args, t)).await?.0)
    }
    pub(crate) fn query(&self, method: Key, params: V, timeout: Timeout) -> Query {
        let now = Instant::now();
        let left = self.deadline.map(|d| d.saturating_duration_since(now));
        Query {
            source: self.clone(),
            method,
            params,
            timeout: timeout.into_iter().chain(left).min(),
            fresh_diagnostics: false,
            diagnostics_since: None,
        }
    }
    pub async fn outline(&self, pool: &Pool) -> Reply {
        let doc = json!({"textDocument":{"uri":self.uri}});
        self.request(pool, "textDocument/documentSymbol", doc).await
    }
}
pub(crate) fn string<'a>(a: &'a V, k: &str) -> Result<&'a str> {
    a[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("expected nonempty {k}").into())
}
fn position(a: &V, prefix: &str) -> Reply {
    let num = |key: &str| {
        let k = format!("{prefix}{key}");
        let n = a[&k].as_u64().filter(|&n| n <= i32::MAX as u64);
        n.ok_or_else(|| format!("expected nonnegative integer {k}"))
    };
    Ok(json!({"line":num("line")?,"character":num("character")?}))
}
fn convert(src: &Source, p: &V) -> Reply {
    if src.encoding == PositionEncoding::Utf16 {
        return Ok(p.clone());
    }
    PositionEncoding::Utf16
        .convert_position(&src.text, p, src.encoding)
        .ok_or_else(|| "invalid UTF-16 position".into())
}
fn path(root: &Path, a: &V) -> Result<std::path::PathBuf> {
    let raw = string(a, "path")?;
    let path = Path::new(raw);
    let valid = path.is_absolute() || is_truly_relative(path);
    let hint = "use a relative path or an absolute path";
    ensure!(valid, "invalid path {raw:?}; {hint}");
    project_file(root, &simplified(root).join(path))
}
pub async fn run(pool: &Pool, call: V) -> Reply {
    let name = string(&call, "name")?;
    let &(_, method, flags, _, req) = spec(name).ok_or("unknown tool")?;
    let a = &call["arguments"];
    if name == "status" {
        let v = &a["include_available"];
        let include = v.is_null() || v.as_bool().ok_or("expected boolean include_available")?;
        return pool.status(include).await;
    }
    if let Some(v) = a.get("dry_run").filter(|_| flags & MUT != 0) {
        ensure!(flags & DRY != 0, "{name} does not support dry_run");
        ensure!(v.is_boolean(), "expected boolean dry_run");
    }
    if let Some(v) = a.get("feedback") {
        ensure!(
            supports_feedback(name, flags),
            "{name} does not support feedback"
        );
        ensure!(v.is_boolean(), "expected boolean feedback");
    }
    let mut guard = None;
    if flags & MUT != 0 && !is_dry_run(&call) {
        guard = Some(pool.edits.clone().lock_owned().await);
    }
    let server = a.get("server").map(|_| string(a, "server")).transpose()?;
    let file = || a.get("path").map(|_| path(&pool.root, a)).transpose();
    if name == "restart_language_server" {
        return pool.restart(file()?.as_deref(), server).await;
    }
    if name == "find_symbol" {
        let query = string(a, "query")?;
        let src = match file()? {
            Some(p) => Some(pool.source(&p, server, a["scope"] == "file").await?),
            None => None,
        };
        return symbols::search(pool, src, server, query, a).await;
    }
    let file = path(&pool.root, a)?;
    let steps: &[(&str, &str)] = match name {
        "incoming_calls" => &[("incoming", "callHierarchy/incomingCalls")],
        "outgoing_calls" => &[("outgoing", "callHierarchy/outgoingCalls")],
        "type_hierarchy" => &[
            ("supertypes", "typeHierarchy/supertypes"),
            ("subtypes", "typeHierarchy/subtypes"),
        ],
        _ => &[],
    };
    if let Some(dir) = a.get("direction").filter(|_| !steps.is_empty()) {
        let types = name == "type_hierarchy";
        ensure!(types, "{name} does not support direction");
        let valid = dir == "both" || dir == "supertypes" || dir == "subtypes";
        ensure!(valid, "invalid direction");
    }
    let (diag, action) = (name == "diagnostics", name == "code_actions");
    let coords = a.get("line").is_some() || a.get("character").is_some();
    let end = a.get("end_line").is_some() || a.get("end_character").is_some();
    if let Some(value) = a.get("fresh") {
        ensure!(
            diag && value.is_boolean(),
            "expected boolean fresh for diagnostics"
        );
    }
    if diag && coords {
        return Err("diagnostics accepts optional 'name', not line/character".into());
    }
    if let Some(changed) = a.get("changed") {
        let files = changed.as_array().ok_or("expected changed file paths")?;
        ensure!(
            diag && files.len() <= 16,
            "expected up to 16 changed files for diagnostics"
        );
        let paths = files
            .iter()
            .map(|f| path(&pool.root, &json!({"path":f})))
            .collect::<Result<_>>()?;
        pool.refresh_files(&file, paths).await?;
    }
    let inspect = match (name, a.get("context")) {
        ("read_symbol", Some(v)) => v.as_bool().ok_or("expected boolean context")?,
        _ => false,
    };
    let sources = if diag || action {
        if action {
            validate_context(a)?;
        }
        pool.sources(&file, server).await?
    } else {
        let outline = !inspect && matches!(name, "symbols" | "read_symbol");
        vec![pool.source(&file, server, outline).await?]
    };
    let src = &sources[0];
    // Git hunks refer to disk lines. An attached editor may have different
    // text, and the file can also change between outline and references.
    if matches!(name, "symbols" | "references")
        && let Some(expected) = a["_snapshot"].as_str()
    {
        ensure!(
            crate::impact::digest(src.text.as_bytes()) == expected,
            "source differs from the Git snapshot, save editor changes and retry"
        );
    }
    if name == "incoming_calls" && a.get("names").is_some() {
        return crate::calls::batch(pool, src, a).await;
    }
    let coverage = match (name, a.get("coverage")) {
        ("references", Some(v)) => v.as_bool().ok_or("coverage must be a boolean")?,
        _ => false,
    };
    if name == "references" && a.get("names").is_some() {
        let names = items(&a["names"]);
        ensure!((1..=16).contains(&names.len()), "expected 1 to 16 names");
        let scope = crate::calls::Options::parse(&pool.root, a, true)?;
        let format = reference_format(a)?;
        let audit = audited(a, format)?;
        let mut src = src.clone();
        src.deadline = Some(Instant::now() + crate::mux::request_limit());
        let outline = symbols::rows(&src.outline(pool).await?);
        let (src, outline, scope) = (&src, &outline, &scope);
        let rows = batch_rows(names, |name| async move {
            let symbol = symbols::resolve_rows(outline, name, true)?;
            if let Some(uri) = symbol["uri"].as_str() {
                ensure!(uri_key(uri) == src.uri, "symbol belongs to another file");
            }
            let start = symbols::selection(&symbol)?;
            let result =
                references(pool, src, start, Some(&symbol), format, Some(scope), (audit, false)).await?;
            ensure!(!result.is_null(), "no reference data");
            Ok(result)
        })
        .await?;
        return reference_reply(pool, src, rows, coverage).await;
    }
    if name == "read_symbol"
        && let Some(names) = a["name"].as_array()
    {
        ensure!(
            !coords && !inspect,
            "batch reads do not support coordinates or context"
        );
        return crate::read::batch(src, &src.outline(pool).await?, names);
    }
    if name == "symbols" {
        return src.outline(pool).await;
    }
    if name == "extract_function" {
        return edits::extract(pool, src, a, guard).await;
    }
    let symbol = if a.get("name").is_some() {
        ensure!(!(coords || action && end), "use name or coordinates");
        let outline = src.outline(pool).await?;
        // Keep edits and previews on exact server names.
        let allow_short = flags & MUT == 0 && name != "rename_preview";
        Some(symbols::resolve_rows(
            &symbols::rows(&outline),
            string(a, "name")?,
            allow_short,
        )?)
    } else {
        None
    };
    if req.contains(&"name") {
        let target = symbol.ok_or("expected name")?;
        if name == "read_symbol" {
            let mut symbol = symbols::with_source(&src.text, src.encoding, target)?;
            if inspect {
                symbol["context"] = crate::calls::inspect(pool, src, &symbol).await?;
            }
            return Ok(symbol);
        }
        return edits::structural(pool, src, name, &target, a, guard).await;
    }
    if diag {
        let filter = symbol.as_ref().map(|s| &s["range"]);
        return fan_out(pool, method, sources, a, filter).await;
    }
    let start = match &symbol {
        Some(s) => symbols::selection(s)?,
        None => convert(src, &position(a, "")?)?,
    };
    if action {
        let stop = if end {
            let q = position(a, "end_")?;
            ensure!(coord(a) <= coord(&q), "reversed range");
            convert(src, &q)?
        } else {
            start.clone()
        };
        let range = json!({"start":start,"end":stop});
        return fan_out(pool, method, sources, a, Some(&range)).await;
    }
    if name == "references" {
        let scope = if a.get("within").is_some() || a.get("exclude_tests").is_some() {
            Some(crate::calls::Options::parse(&pool.root, a, true)?)
        } else {
            None
        };
        let format = reference_format(a)?;
        let audit = audited(a, format)?;
        let symbol = symbol.as_ref();
        let rows = references(pool, src, start, symbol, format, scope.as_ref(), (audit, a["_declared"] == true)).await?;
        return reference_reply(pool, src, rows, coverage).await;
    }
    let mut params = json!({"textDocument":{"uri":src.uri},"position":start});
    if method == "textDocument/references" {
        params["context"] = json!({"includeDeclaration":false});
    }
    let rename = method == "textDocument/rename";
    if rename {
        if let Some(keep) = a.get("_keep_comments") {
            ensure!(
                keep == true && src.server_name == "gopls" && src.language_id == "go",
                "--keep-comments requires a Go file and gopls"
            );
        }
        params["newName"] = json!(string(a, "new_name")?);
    }
    let started = SystemTime::now();
    let (data, version) = pool.request(src.query(method, params, None)).await?;
    if rename {
        let preview = name == "rename_preview" || a["dry_run"] == true;
        let mut plan = edits::plan(pool, src, data, preview, started, version, guard)?;
        plan.kind = edits::Kind::Rename(edits::Rename {
            old: crate::review::identifier(src, &start).unwrap_or_default(),
            new: string(a, "new_name")?.to_owned(),
            verify: a["verify"] != false,
            skipped_comments: (a["_keep_comments"] == true).then_some(0),
            at: start,
        });
        return pool.apply(plan, a["feedback"] != false).await;
    }
    if name == "referencing_symbols" {
        return symbols::enclosing(pool, src, &start, data).await;
    }
    if steps.is_empty() {
        return Ok(data);
    }
    let mut result = vec![];
    let dir = a["direction"].as_str().unwrap_or("both");
    for item in items(&data) {
        let mut row = json!({"item":item});
        for &(key, step) in steps {
            if dir == "both" || dir == key {
                row[key] = src.request(pool, step, json!({"item":item})).await?;
            }
        }
        result.push(row);
    }
    Ok(V::Array(result))
}
// A single request deadline bounds each batch. Run only two lookups at a
// time and preserve every validated name even when individual requests fail.
pub(crate) async fn batch_rows<'a, F: Future<Output = Reply> + Send>(
    names: &'a [V],
    lookup: impl Fn(&'a str) -> F,
) -> Reply {
    let mut rows = serde_json::Map::new();
    let mut size = 0;
    let mut insert = |name: &str, result: Reply| -> Result<()> {
        let row = result.unwrap_or_else(|err| json!({"error":err.to_string()}));
        size += serde_json::to_string(name)?.len() + row.to_string().len() + 2;
        ensure!(
            size < MAX_FRAME_BYTES - 1024,
            "batch too large, request fewer names"
        );
        rows.insert(name.to_owned(), row);
        Ok(())
    };
    for pair in names.chunks(2) {
        let first = pair[0].as_str().ok_or("expected nonempty names")?;
        if let Some(second) = pair.get(1) {
            let second = second.as_str().ok_or("expected nonempty names")?;
            let (a, b) = tokio::join!(lookup(first), lookup(second));
            insert(first, a)?;
            insert(second, b)?;
        } else {
            insert(first, lookup(first).await)?;
        }
    }
    Ok(V::Object(rows))
}

async fn reference_reply(pool: &Pool, src: &Source, rows: V, coverage: bool) -> Reply {
    if !coverage {
        return Ok(rows);
    }
    let coverage = pool.reference_coverage(src.group).await?;
    Ok(json!({"results":rows, "coverage":coverage}))
}

async fn references(
    pool: &Pool,
    src: &Source,
    start: V,
    symbol: Option<&V>,
    format: &str,
    scope: Option<&crate::calls::Options>,
    (audit, declared): (bool, bool),
) -> Reply {
    let lines = format.starts_with("lines");
    let usage = lines || matches!(format, "usage" | "usage_source" | "impact");
    let params = json!({"textDocument":{"uri":src.uri},"position":start,
        "context":{"includeDeclaration":!usage}});
    let data = src.request(pool, "textDocument/references", params).await?;
    // Some servers echo the selected declaration even when excluded.
    // Coordinate queries can target a use, so only filter named declarations.
    let declaration = symbol
        .filter(|_| usage)
        .and_then(|s| s.get("selectionRange"))
        .filter(|range| range.is_object());
    let mut data = data;
    if lines && declared && let Some(rows) = data.as_array_mut() {
        rows.retain(|row| {
            row["range"]["start"] != start || row["uri"].as_str().is_none_or(|u| uri_key(u) != src.uri)
        });
    }
    let report = if audit {
        audit_references(pool, src, &start, symbol, &data, scope).await?
    } else {
        None
    };
    let mut rows = symbols::reference_rows(pool, src, data, format, scope, declaration).await?;
    if let Some(report) = report {
        rows["audit"] = report;
    }
    Ok(rows)
}

fn audited(a: &V, format: &str) -> Result<bool> {
    let Some(value) = a.get("audit") else {
        return Ok(false);
    };
    let audit = value.as_bool().ok_or("audit must be a boolean")?;
    ensure!(
        !audit || matches!(format, "usage" | "usage_source" | "sites" | "lines" | "lines_scope"),
        "audit requires format usage, usage_source or sites"
    );
    Ok(audit)
}

async fn audit_references(
    pool: &Pool,
    src: &Source,
    start: &V,
    symbol: Option<&V>,
    data: &V,
    scope: Option<&crate::calls::Options>,
) -> Result<Option<V>> {
    let Some(name) = crate::review::identifier(src, start) else {
        return Ok(None);
    };
    let (root, uri, encoding) = (pool.root.clone(), src.uri.clone(), src.encoding);
    let (data, scope) = (data.clone(), scope.cloned());
    // The declaration is a known match even when the server leaves it out.
    let own = match symbol.and_then(|s| s.get("selectionRange")) {
        Some(range) => range.clone(),
        None => json!({"start":start}),
    };
    let scan = tokio::task::spawn_blocking(move || {
        let mut known = crate::audit::Known::new();
        let mut paths = std::collections::HashMap::new();
        for row in items(&data) {
            let Some(raw) = row["uri"].as_str() else {
                continue;
            };
            let path = paths
                .entry(raw)
                .or_insert_with(|| symbols::display_path(&root, &uri_key(raw)));
            crate::audit::insert(&mut known, path.clone(), std::iter::once(&row["range"]));
        }
        let own_path = symbols::display_path(&root, &uri);
        crate::audit::insert(&mut known, own_path, std::iter::once(&own));
        let overlay = std::collections::HashMap::new();
        let accepts = |rel: &str| scope.as_ref().is_none_or(|s| s.accepts(rel));
        let path = file_path(&uri)?;
        crate::audit::scan(&root, &path, &name, &known, encoding, &overlay, accepts)
    });
    let Some(mut audit) = scan.await.map_err(|e| e.to_string())? else {
        return Ok(Some(json!("not available for this language")));
    };
    pool.settle(src, start, &mut audit).await;
    Ok(Some(audit.json(false)))
}

fn validate_context(a: &V) -> Result<()> {
    let (d, only) = (&a["diagnostics"], &a["only"]);
    if !(d.is_null() || d.is_array() && items(d).iter().all(V::is_object)) {
        return Err("expected diagnostics to be an array of objects".into());
    }
    let valid = |v: &V| v.as_str().is_some_and(|s| !s.is_empty());
    if !(only.is_null() || only.is_array() && items(only).iter().all(valid)) {
        return Err("expected only to be an array of nonempty strings".into());
    }
    Ok(())
}
fn context(src: &Source, a: &V, multi: bool) -> Reply {
    let mut out = vec![];
    for d in items(&a["diagnostics"]) {
        let mut clean = d.clone();
        let obj = clean.as_object_mut().unwrap();
        let server = match obj.remove("_server") {
            Some(V::String(s)) if !s.is_empty() => Some(s),
            Some(V::Null) | None => None,
            _ => return Err("diagnostic _server must be a nonempty string".into()),
        };
        let from = match obj.remove("_encoding") {
            Some(V::String(s)) => PositionEncoding::parse(&s)?,
            None | Some(V::Null) if multi || server.is_some() => PositionEncoding::Utf16,
            None | Some(V::Null) => src.encoding,
            _ => return Err("diagnostic _encoding must be a position encoding string".into()),
        };
        if server.is_some_and(|s| s != src.server_name) {
            continue;
        }
        if from != src.encoding && !clean["range"].is_null() {
            clean["range"] = from
                .convert_range_clamped(&src.text, &clean["range"], src.encoding)
                .ok_or("invalid diagnostic range")?;
        }
        out.push(clean);
    }
    let mut ctx = json!({"diagnostics":out});
    if !a["only"].is_null() {
        ctx["only"] = a["only"].clone();
    }
    Ok(ctx)
}
fn normalize(src: &Source, item: &mut V) -> Result<()> {
    let r = item.get("range").ok_or("missing range")?;
    item["range"] = src
        .encoding
        .convert_range_clamped(&src.text, r, PositionEncoding::Utf16)
        .ok_or("invalid range for position encoding")?;
    Ok(())
}
fn action(src: &Source, a: &mut V) -> Result<()> {
    ensure!(a.is_object(), "expected code action object");
    a["_server"] = json!(src.server_name);
    if src.encoding == PositionEncoding::Utf16 {
        return Ok(());
    }
    let ranges = |list: Option<&mut V>| {
        if let Some(V::Array(items)) = list {
            return items.iter_mut().try_for_each(|d| normalize(src, d));
        }
        Ok(())
    };
    ranges(a.get_mut("diagnostics"))?;
    let target = uri_key(&src.uri);
    if let Some(V::Object(changes)) = a.pointer_mut("/edit/changes") {
        for (uri, list) in changes {
            if uri_key(uri) == target {
                ranges(Some(list))?;
            }
        }
    }
    if let Some(V::Array(docs)) = a.pointer_mut("/edit/documentChanges") {
        for c in docs {
            let uri = c["textDocument"]["uri"].as_str();
            if uri.is_some_and(|u| uri_key(u) == target) {
                ranges(c.get_mut("edits"))?;
            }
        }
    }
    Ok(())
}
async fn fan_out(p: &Pool, method: Key, srcs: Vec<Source>, a: &V, range: Option<&V>) -> Reply {
    let multi = srcs.len() > 1;
    let primary = &srcs[0];
    let diag = method == "textDocument/diagnostic";
    let fresh = diag && a["fresh"] == true;
    let filter = range.filter(|_| diag);
    let offset = |p: &V| primary.encoding.offset(&primary.text, p);
    let bounds = filter.and_then(|r| Some((offset(&r["start"])?, offset(&r["end"])?)));
    let range = if let Some(r) = range.filter(|_| !diag) {
        let (p, q) = (&r["start"], &r["end"]);
        let b = offset(p).ok_or("invalid start position")?;
        let e = offset(q).ok_or("invalid end position")?;
        ensure!(coord(p) <= coord(q) && b <= e, "reversed range");
        Some((p, q, b, e))
    } else {
        None
    };
    let mut tasks = tokio::task::JoinSet::new();
    for (i, src) in srcs.into_iter().enumerate() {
        let mut params = json!({"textDocument":{"uri":src.uri}});
        if let Some((p, q, b, e)) = range {
            let pos = |n, p: &V| match i {
                0 => Some(p.clone()),
                _ => src.encoding.position(&src.text, n),
            };
            let (Some(start), Some(end)) = (pos(b, p), pos(e, q)) else {
                continue;
            };
            params["range"] = json!({"start":start,"end":end});
            params["context"] = context(&src, a, multi)?;
        }
        let pool = p.clone();
        tasks.spawn(async move {
            let t = (i > 0).then_some(Duration::from_secs(5));
            let mut query = src.query(method, params, t);
            query.fresh_diagnostics = fresh;
            let res = pool.request(query).await.map(|p| p.0);
            (i, src, res)
        });
    }
    let mut replies = vec![];
    while let Some(task) = tasks.join_next().await {
        replies.push(task.map_err(|e| format!("{method} task failed: {e}"))?);
    }
    replies.sort_by_key(|r| r.0);
    let mut merged = vec![];
    for (i, src, res) in replies {
        let data = match res {
            Err(_) if i > 0 => continue,
            r => r?,
        };
        let rows = data.get("items").filter(|_| diag).unwrap_or(&data);
        let valid = !diag || i != 0 || rows.is_array();
        ensure!(valid, "expected diagnostic items");
        let utf = src.encoding == PositionEncoding::Utf16;
        let byte = |p: &V| src.encoding.offset_clamped(&src.text, p);
        for row in items(rows) {
            let mut item = row.clone();
            if diag {
                let r = &item["range"];
                if let Some((a, b)) = bounds {
                    let pair = (byte(&r["start"]), byte(&r["end"]));
                    if !matches!(pair, (Some(c), Some(d)) if (a <= c && d <= b) || (a < d && c < b))
                    {
                        continue;
                    }
                } else if filter.is_some_and(|f| !symbols::intersects(f, r)) {
                    continue;
                }
                if item.is_object() {
                    item["_server"] = json!(src.server_name);
                    if !multi && !utf {
                        item["_encoding"] = json!(src.encoding.as_str());
                    }
                }
            }
            let result = match (multi, diag) {
                (true, false) => action(&src, &mut item),
                (true, true) if !utf => normalize(&src, &mut item),
                _ => Ok(()),
            };
            match result {
                Ok(()) => merged.push(item),
                Err(e) if i == 0 => return Err(e),
                Err(_) => (),
            }
        }
    }
    if diag && multi {
        merged.sort_by_key(|d| {
            let p = &d["range"]["start"];
            let n = |k: &str| p[k].as_u64().unwrap_or(0);
            (n("line"), n("character"))
        });
    }
    Ok(V::Array(merged))
}
#[test]
fn reference_formats() {
    let catalog = Catalog::new(true);
    assert!(catalog.visible("references"));
    assert!(!catalog.visible("referencing_symbols"));
    assert_eq!(reference_format(&json!({"name":"f"})).unwrap(), "full");
    assert_eq!(
        reference_format(&json!({"names":["f"]})).unwrap(),
        "occurrences"
    );
    for format in [
        "compact",
        "full",
        "sites",
        "occurrences",
        "usage",
        "usage_source",
        "impact",
    ] {
        let single = json!({"name":"f","format":format});
        let batch = json!({"names":["f"],"format":format});
        assert_eq!(
            compact_output("references", &single).unwrap(),
            format == "compact"
        );
        assert_eq!(
            compact_output("references", &batch).is_err(),
            matches!(format, "compact" | "full")
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn batch_limits_concurrency_and_retains_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let active = &AtomicUsize::new(0);
    let peak = &AtomicUsize::new(0);
    let names = json!(["first", "missing", "last"]);
    let rows = batch_rows(items(&names), |name| async move {
        peak.fetch_max(active.fetch_add(1, Relaxed) + 1, Relaxed);
        tokio::task::yield_now().await;
        active.fetch_sub(1, Relaxed);
        ensure!(name != "missing", "no symbol");
        Ok(json!(name))
    })
    .await
    .unwrap();
    assert_eq!(peak.load(Relaxed), 2);
    assert_eq!(
        rows,
        json!({"first":"first","missing":{"error":"no symbol"},"last":"last"})
    );
}

#[test]
fn contracts_and_encodings() {
    let tools = Catalog::default().list();
    assert_eq!(tools.len(), 25);
    for t in tools {
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
        let name = t["name"].as_str().unwrap();
        let props = &t["inputSchema"]["properties"];
        if mutating(name) && name != "restart_language_server" {
            assert_eq!(props["feedback"]["default"], true, "{name}");
        } else {
            assert!(props.get("feedback").is_none(), "{name}");
        }
        let format = &props["format"];
        if matches!(
            name,
            "read_symbol" | "referencing_symbols" | "incoming_calls" | "rename_symbol"
        ) {
            assert_eq!(format["default"], "compact");
            assert_eq!(format["enum"], json!(["compact", "full"]));
        } else if name == "implementations" {
            assert_eq!(format["default"], "full");
        } else if name == "references" {
            assert!(format.get("default").is_none());
            assert_eq!(props["names"]["maxItems"], 16);
            assert_eq!(props["coverage"]["type"], "boolean");
        } else {
            assert!(format.is_null(), "{name}");
        }
    }
    assert!(compact_output("hover", &json!({"format":"compact"})).is_err());
    assert!(mutating("rename_symbol") && !mutating("rename_preview"));
    let mut src = Source::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    src.encoding = PositionEncoding::Utf8;
    src.text = Arc::new("🦀 fn".into());
    assert!(validate_context(&json!({"only":[""]})).is_err());
    let range = json!({"start":{"line":0,"character":3},"end":{"line":0,"character":5}});
    let args = json!({"diagnostics":[{"range":range,"_server":"test"},{"_server":"other"}]});
    let mut result = context(&src, &args, false).unwrap();
    let d = &result["diagnostics"];
    assert_eq!(items(d).len(), 1);
    assert_eq!(d[0]["range"]["start"]["character"], 5);
    action(&src, &mut result).unwrap();
    assert_eq!(result["diagnostics"][0]["range"], range);
    let mut plan = edits::Plan {
        source: src,
        changes: vec![],
        preview: false,
        kind: edits::Kind::Structural,
        guard: None,
        started: SystemTime::now(),
    };
    assert!(plan.validate(&[None], |_| None).is_err());
    plan.publish().unwrap();
}
