use crate::{
    Result, edits,
    lsp::{PositionEncoding, is_truly_relative, project_file, simplified, uri_key},
    mux::Pool,
    symbols,
};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;

const TOOLS: &[(&str, &str, &str)] = &[
    (
        "status",
        "",
        "List connected projects. Pass 'path' or 'root' for one project's broker PID, language servers, attached editors, position encodings, and available servers.",
    ),
    (
        "restart_language_server",
        "",
        "Restart a headless language server. Requires 'path' or 'server'. Refused while an editor is attached.",
    ),
    (
        "symbols",
        "textDocument/documentSymbol",
        "List the file's symbol hierarchy and ranges.",
    ),
    (
        "read_symbol",
        "textDocument/documentSymbol",
        "Read one exact symbol or parent/child name path.",
    ),
    (
        "find_symbol",
        "workspace/symbol",
        "Search workspace symbols or symbols within path. Filter by kind and optionally include children and source.",
    ),
    (
        "definition",
        "textDocument/definition",
        "Locate a definition.",
    ),
    (
        "references",
        "textDocument/references",
        "Find uses including the declaration.",
    ),
    (
        "referencing_symbols",
        "textDocument/references",
        "Find uses without the declaration and identify their enclosing symbols.",
    ),
    (
        "implementations",
        "textDocument/implementation",
        "Locate implementations.",
    ),
    (
        "hover",
        "textDocument/hover",
        "Get types and documentation.",
    ),
    (
        "type_definition",
        "textDocument/typeDefinition",
        "Locate a type definition.",
    ),
    (
        "document_highlights",
        "textDocument/documentHighlight",
        "Find file-local highlights with optional read/write kinds.",
    ),
    (
        "signature_help",
        "textDocument/signatureHelp",
        "Get signatures at a call site.",
    ),
    (
        "code_actions",
        "textDocument/codeAction",
        "List available actions at a range or position across applicable servers. Does not execute commands.",
    ),
    (
        "type_hierarchy",
        "textDocument/prepareTypeHierarchy",
        "Get direct supertypes and/or subtypes.",
    ),
    (
        "incoming_calls",
        "textDocument/prepareCallHierarchy",
        "Find direct callers.",
    ),
    (
        "outgoing_calls",
        "textDocument/prepareCallHierarchy",
        "Find direct callees.",
    ),
    (
        "diagnostics",
        "textDocument/diagnostic",
        "Get diagnostics for a file or named symbol across applicable primary and auxiliary servers.",
    ),
    (
        "rename_preview",
        "textDocument/rename",
        "Preview a validated workspace rename without writing.",
    ),
    (
        "rename_symbol",
        "textDocument/rename",
        "Apply a workspace rename to existing project files.",
    ),
    (
        "replace_symbol_body",
        "",
        "Replace a complete symbol definition including its signature.",
    ),
    (
        "insert_before_symbol",
        "",
        "Insert literal content immediately before the symbol range. Include whitespace.",
    ),
    (
        "insert_after_symbol",
        "",
        "Insert literal content immediately after the symbol range. Include whitespace.",
    ),
    (
        "safe_delete_symbol",
        "textDocument/references",
        "Remove a definition only if the server reports no uses outside it.",
    ),
];

pub fn known(name: &str) -> bool {
    TOOLS.iter().any(|t| t.0 == name)
}

pub fn mutating(name: &str) -> bool {
    matches!(
        name,
        "restart_language_server"
            | "rename_symbol"
            | "replace_symbol_body"
            | "insert_before_symbol"
            | "insert_after_symbol"
            | "safe_delete_symbol"
    )
}

fn supports_dry_run(name: &str) -> bool {
    mutating(name) && name != "restart_language_server"
}

pub fn is_dry_run(call: &Value) -> bool {
    let name = call["name"].as_str().unwrap_or_default();
    supports_dry_run(name) && call["arguments"]["dry_run"] == true
}

pub fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|&(name, _, description)| schema(name, description))
        .collect()
}

fn schema(name: &str, description: &str) -> Value {
    let string = json!({"type": "string", "minLength": 1});
    let mut props = json!({
        "root": {
            "type": "string",
            "minLength": 1,
            "description": "Optional project root directory when working across multiple repositories."
        }
    });
    let mut required = vec![];
    let mut schema = json!({"type": "object", "additionalProperties": false});

    if name != "status" {
        props["server"] = json!({
            "type": "string",
            "minLength": 1,
            "description": "Optional language server name (call status to see available servers)."
        });
    }
    let path_prop = json!({
        "type": "string",
        "minLength": 1,
        "description": "File path (absolute recommended, or relative to project root)."
    });
    props["path"] = path_prop;
    if !matches!(name, "status" | "find_symbol" | "restart_language_server") {
        required.push("path");
    }

    let selector = json!({
        "type": "string",
        "minLength": 1,
        "description": "Unique name or parent/child path (prefix / for full path). Provide either 'name' OR both 'line' and 'character'."
    });
    let name_only_selector = json!({
        "type": "string",
        "minLength": 1,
        "description": "Unique symbol name or parent/child path (prefix / for full path)."
    });

    match name {
        "status" => {
            props["include_available"] = json!({
                "type": "boolean",
                "default": true,
                "description": "Include discovered available servers in single-project status output (default true)."
            });
        }
        "symbols" => (),
        "restart_language_server" => {
            props["path"]["description"] = json!(
                "File path (absolute recommended, or relative to project root). Required unless 'server' is provided."
            );
            props["server"]["description"] = json!(
                "Language server name (call status to see available servers). Required unless 'path' is provided."
            );
        }
        "find_symbol" => {
            props["query"] = json!({"type": "string", "minLength": 1, "description": "Substring or symbol path query."});
            required.push("query");
            props["scope"] = json!({"type": "string", "enum": ["file", "workspace"], "default": "workspace", "description": "Search workspace index or only the given file."});
            props["kinds"] = json!({"type": "array", "items": {"anyOf": [{"type": "integer", "minimum": 1, "maximum": 26}, {"type": "string"}]}, "description": "LSP SymbolKind numbers (1-26) or names (e.g. function, struct, class)."});
            props["depth"] = json!({"type": "integer", "minimum": 0, "maximum": 32, "description": "Levels of nested children to include."});
            props["include_body"] =
                json!({"type": "boolean", "description": "Include symbol source text."});
            props["limit"] = json!({"type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum results to return (default 100)."});
        }
        "read_symbol"
        | "safe_delete_symbol"
        | "replace_symbol_body"
        | "insert_before_symbol"
        | "insert_after_symbol"
        | "diagnostics" => {
            props["name"] = if name == "diagnostics" {
                json!({
                    "type": "string",
                    "minLength": 1,
                    "description": "Optional unique symbol name or parent/child path (prefix / for full path) to filter diagnostics to that symbol's range."
                })
            } else {
                name_only_selector
            };
            if name != "diagnostics" {
                required.push("name");
            }
            if matches!(
                name,
                "replace_symbol_body" | "insert_before_symbol" | "insert_after_symbol"
            ) {
                required.push("content");
                props["content"] = json!({"type": "string", "minLength": 1, "description": "Literal replacement or inserted text."});
            }
        }
        _ => {
            props["name"] = selector;
            props["line"] = json!({"type": "integer", "minimum": 0, "description": "Zero-based line. Provide with 'character' instead of 'name'."});
            props["character"] = json!({"type": "integer", "minimum": 0, "description": "Zero-based UTF-16 column. Provide with 'line' instead of 'name'."});
            if matches!(name, "rename_preview" | "rename_symbol") {
                props["new_name"] = json!({"type": "string", "minLength": 1, "description": "New identifier name."});
                required.push("new_name");
            }
            if name == "type_hierarchy" {
                props["direction"] = json!({"type": "string", "enum": ["both", "supertypes", "subtypes"], "default": "both", "description": "Hierarchy traversal direction."});
            }
            if name == "code_actions" {
                props["end_line"] = json!({"type": "integer", "minimum": 0, "description": "Optional range end line (zero-based)."});
                props["end_character"] = json!({"type": "integer", "minimum": 0, "description": "Optional range end UTF-16 column (zero-based)."});
                props["diagnostics"] = json!({"type": "array", "items": {"type": "object"}, "description": "Optional diagnostics at this range from the diagnostics tool."});
                props["only"] = json!({"type": "array", "items": string, "description": "Optional CodeActionKind filters (e.g. quickfix, refactor)."});
            }
        }
    }

    if supports_dry_run(name) {
        props["dry_run"] = json!({"type": "boolean", "description": "Return the validated WorkspaceEdit without modifying files."});
    }

    let read_only = !mutating(name);
    let destructive = matches!(
        name,
        "rename_symbol" | "replace_symbol_body" | "safe_delete_symbol"
    );

    schema["properties"] = props;
    schema["required"] = json!(required);
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": read_only
        }
    })
}

#[derive(Clone)]
pub struct Source {
    pub server_name: String,
    pub language_id: String,
    pub uri: String,
    pub text: Arc<String>,
    pub group: u64,
    pub revision: u64,
    pub encoding: PositionEncoding,
}

pub struct Query {
    pub method: &'static str,
    pub params: Value,
    pub source: Source,
    pub timeout: Option<Duration>,
}

impl Source {
    #[cfg(test)]
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            server_name: "test".into(),
            language_id: crate::registry::Registry::load(path.parent().unwrap_or(path))
                .map(|r| r.fallback_language_id(path))
                .unwrap_or_else(|_| "plaintext".into()),
            uri: crate::lsp::file_uri(path)?,
            text: Arc::new(std::fs::read_to_string(path)?),
            group: 0,
            revision: 0,
            encoding: PositionEncoding::Utf16,
        })
    }

    pub async fn request(&self, pool: &Pool, method: &'static str, params: Value) -> Result<Value> {
        self.request_with_timeout(pool, method, params, None).await
    }

    pub async fn request_with_timeout(
        &self,
        pool: &Pool,
        method: &'static str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        pool.request(Query {
            method,
            params,
            source: self.clone(),
            timeout,
        })
        .await
        .map(|(data, _)| data)
    }

    pub async fn outline(&self, pool: &Pool) -> Result<Value> {
        self.request(
            pool,
            "textDocument/documentSymbol",
            json!({"textDocument":{"uri":self.uri}}),
        )
        .await
    }
}

fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    Ok(args[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("expected nonempty {key}"))?)
}

fn position(args: &Value, prefix: &str) -> Result<Value> {
    let number = |key: &str| -> Result<u64> {
        Ok(args[format!("{prefix}{key}")]
            .as_u64()
            .filter(|&n| n <= i32::MAX as u64)
            .ok_or_else(|| format!("expected nonnegative integer {prefix}{key}"))?)
    };
    Ok(json!({"line": number("line")?, "character": number("character")?}))
}

fn coordinates(src: &Source, args: &Value, prefix: &str) -> Result<Value> {
    let pos = position(args, prefix)?;
    if src.encoding == PositionEncoding::Utf16 {
        return Ok(pos);
    }
    PositionEncoding::Utf16
        .convert_position(&src.text, &pos, src.encoding)
        .ok_or_else(|| "invalid UTF-16 position".into())
}

fn resolve_tool_path(root: &Path, raw: &str) -> Result<std::path::PathBuf> {
    let p = Path::new(raw);
    if p.is_absolute() {
        project_file(root, p)
    } else if is_truly_relative(p) {
        project_file(root, &simplified(root).join(p))
    } else {
        Err(format!("invalid path {raw:?}; use a relative path or an absolute path").into())
    }
}

pub async fn run(pool: &Pool, call: Value) -> Result<Value> {
    let name = string(&call, "name")?;
    let method = TOOLS.iter().find(|t| t.0 == name).ok_or("unknown tool")?.1;
    let args = &call["arguments"];
    if name == "status" {
        ensure!(
            args.get("include_available")
                .is_none_or(|v| v.is_null() || v.is_boolean()),
            "expected boolean include_available"
        );
        let include_available = args
            .get("include_available")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        return pool.status(include_available).await;
    }

    let guard: Option<OwnedMutexGuard<()>> = if mutating(name) {
        if supports_dry_run(name) {
            ensure!(
                args.get("dry_run").is_none_or(Value::is_boolean),
                "expected boolean dry_run"
            );
            if args["dry_run"] != true {
                Some(pool.edits.clone().lock_owned().await)
            } else {
                None
            }
        } else {
            ensure!(
                args.get("dry_run").is_none(),
                "{name} does not support dry_run"
            );
            Some(pool.edits.clone().lock_owned().await)
        }
    } else {
        None
    };

    let server = if args.get("server").is_some() {
        Some(string(args, "server")?)
    } else {
        None
    };

    if name == "restart_language_server" {
        let path = if args.get("path").is_some() {
            Some(resolve_tool_path(&pool.root, string(args, "path")?)?)
        } else {
            None
        };
        return pool.restart(path.as_deref(), server).await;
    }

    if name == "find_symbol" {
        let query = string(args, "query")?;
        let src = if args.get("path").is_some() {
            let path = resolve_tool_path(&pool.root, string(args, "path")?)?;
            Some(pool.source(&path, server).await?)
        } else {
            None
        };
        return symbols::search(pool, src.as_ref(), server, query, args).await;
    }

    let path = resolve_tool_path(&pool.root, string(args, "path")?)?;

    if name == "diagnostics" {
        return run_diagnostics(pool, &path, server, args).await;
    }
    if name == "code_actions" {
        return run_code_actions(pool, &path, server, args).await;
    }

    let src = pool.source(&path, server).await?;
    if name == "symbols" {
        return src.outline(pool).await;
    }

    let symbol = if args.get("name").is_some() {
        ensure!(
            args.get("line").is_none() && args.get("character").is_none(),
            "use name or coordinates"
        );
        Some(symbols::resolve(
            &src.outline(pool).await?,
            string(args, "name")?,
        )?)
    } else {
        None
    };

    let mut params = json!({"textDocument":{"uri":src.uri}});
    if matches!(
        name,
        "read_symbol"
            | "insert_before_symbol"
            | "insert_after_symbol"
            | "replace_symbol_body"
            | "safe_delete_symbol"
    ) {
        let s = symbol.ok_or("expected name")?;
        if name == "read_symbol" {
            return symbols::with_source(&src.text, src.encoding, s);
        }
        return edits::structural(pool, &src, name, &s, args, guard).await;
    }

    let pos = if let Some(s) = &symbol {
        symbols::selection(s)?
    } else {
        coordinates(&src, args, "")?
    };
    params["position"] = pos;

    if matches!(name, "references" | "referencing_symbols") {
        params["context"] = json!({"includeDeclaration": name == "references"});
    }
    if matches!(name, "rename_preview" | "rename_symbol") {
        params["newName"] = json!(string(args, "new_name")?);
    }

    let started = std::time::SystemTime::now();
    let (data, version) = pool
        .request(Query {
            source: src.clone(),
            method,
            params,
            timeout: None,
        })
        .await?;

    match name {
        "rename_symbol" => edits::apply(pool, &src, data, args, started, version, guard).await,
        "rename_preview" => {
            edits::apply_with_preview(pool, &src, data, true, started, version, None).await
        }
        "referencing_symbols" => symbols::enclosing(pool, src.group, data).await,
        "incoming_calls" | "outgoing_calls" | "type_hierarchy" => {
            hierarchy(pool, &src, name, args, data).await
        }
        _ => Ok(data),
    }
}

async fn run_diagnostics(
    pool: &Pool,
    path: &Path,
    server: Option<&str>,
    args: &Value,
) -> Result<Value> {
    ensure!(
        args.get("line").is_none() && args.get("character").is_none(),
        "diagnostics accepts optional 'name', not line/character"
    );
    let sources = pool.sources(path, server).await?;
    let primary = &sources[0];
    let symbol = if args.get("name").is_some() {
        Some(symbols::resolve(
            &primary.outline(pool).await?,
            string(args, "name")?,
        )?)
    } else {
        None
    };
    let symbol_bytes = symbol.as_ref().and_then(|s| {
        Some((
            primary
                .encoding
                .offset(&primary.text, &s["range"]["start"])?,
            primary.encoding.offset(&primary.text, &s["range"]["end"])?,
        ))
    });

    let mut tasks = tokio::task::JoinSet::new();
    for (idx, src) in sources.iter().cloned().enumerate() {
        let pool = pool.clone();
        let aux_limit = (idx > 0).then_some(Duration::from_secs(5));
        tasks.spawn(async move {
            let params = json!({"textDocument":{"uri":src.uri}});
            let res = src
                .request_with_timeout(&pool, "textDocument/diagnostic", params, aux_limit)
                .await;
            (idx, src, res)
        });
    }

    let mut responses = vec![];
    while let Some(joined) = tasks.join_next().await {
        responses.push(joined.map_err(|e| format!("diagnostic task failed: {e}"))?);
    }
    responses.sort_by_key(|(idx, _, _)| *idx);

    let multi = sources.len() > 1;
    let mut merged = vec![];
    for (idx, src, res) in responses {
        let data = match res {
            Ok(data) => data,
            Err(err) if idx == 0 => return Err(err),
            Err(_) => continue,
        };
        let Some(items) = data.get("items").unwrap_or(&data).as_array() else {
            if idx == 0 {
                return Err("expected diagnostic items".into());
            }
            continue;
        };
        for item in items {
            let keep = match (&symbol, symbol_bytes) {
                (Some(_), Some((s_start, s_end))) => {
                    if let (Some(d_start), Some(d_end)) = (
                        src.encoding
                            .offset_clamped(&src.text, &item["range"]["start"]),
                        src.encoding
                            .offset_clamped(&src.text, &item["range"]["end"]),
                    ) {
                        (s_start <= d_start && d_end <= s_end)
                            || (s_start < d_end && d_start < s_end)
                    } else {
                        false
                    }
                }
                (Some(s), None) => symbols::intersects(&s["range"], &item["range"]),
                (None, _) => true,
            };
            if keep {
                let mut item = item.clone();
                if multi {
                    if src.encoding != PositionEncoding::Utf16
                        && let Some(norm) = src.encoding.convert_range_clamped(
                            &src.text,
                            &item["range"],
                            PositionEncoding::Utf16,
                        )
                    {
                        item["range"] = norm;
                    }
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("_server".into(), json!(src.server_name));
                    }
                } else if let Some(obj) = item.as_object_mut() {
                    obj.insert("_server".into(), json!(src.server_name));
                    if src.encoding != PositionEncoding::Utf16 {
                        obj.insert("_encoding".into(), json!(src.encoding.as_str()));
                    }
                }
                merged.push(item);
            }
        }
    }
    if multi {
        merged.sort_by_key(|d| {
            (
                d["range"]["start"]["line"].as_u64().unwrap_or(0),
                d["range"]["start"]["character"].as_u64().unwrap_or(0),
            )
        });
    }
    Ok(Value::Array(merged))
}

fn parse_code_action_diagnostics(args: &Value) -> Result<Vec<Value>> {
    match args.get("diagnostics") {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(items)) => {
            ensure!(
                items.iter().all(Value::is_object),
                "expected diagnostics to be an array of objects"
            );
            Ok(items.clone())
        }
        Some(_) => Err("expected diagnostics to be an array of objects".into()),
    }
}

fn parse_code_action_only(args: &Value) -> Result<Option<Value>> {
    match args.get("only") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            ensure!(
                items
                    .iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.is_empty())),
                "expected only to be an array of nonempty strings"
            );
            Ok(Some(Value::Array(items.clone())))
        }
        Some(_) => Err("expected only to be an array of nonempty strings".into()),
    }
}

fn prepare_server_diagnostics(
    src: &Source,
    diagnostics: &[Value],
    multi: bool,
) -> Result<Vec<Value>> {
    let mut server_diags = Vec::with_capacity(diagnostics.len());
    for d in diagnostics {
        let mut clean = d.clone();
        let obj = clean
            .as_object_mut()
            .ok_or("expected diagnostics to be an array of objects")?;
        let diag_server = match obj.remove("_server") {
            Some(Value::String(s)) if !s.is_empty() => Some(s),
            Some(Value::Null) | None => None,
            Some(_) => return Err("diagnostic _server must be a nonempty string".into()),
        };
        let explicit_encoding = match obj.remove("_encoding") {
            Some(Value::String(s)) => Some(PositionEncoding::parse(&s)?),
            Some(Value::Null) | None => None,
            Some(_) => return Err("diagnostic _encoding must be a position encoding string".into()),
        };
        if diag_server.as_deref().is_some_and(|s| s != src.server_name) {
            continue;
        }
        let source_encoding = match explicit_encoding {
            Some(enc) => Some(enc),
            None if diag_server.is_some() || multi => Some(PositionEncoding::Utf16),
            None => None,
        };
        if let Some(from) = source_encoding
            && from != src.encoding
            && clean.get("range").is_some_and(|r| !r.is_null())
        {
            clean["range"] = from
                .convert_range_clamped(&src.text, &clean["range"], src.encoding)
                .ok_or("invalid diagnostic range")?;
        }
        server_diags.push(clean);
    }
    Ok(server_diags)
}

fn normalize_text_edits(src: &Source, edits: &mut [Value]) {
    for edit in edits {
        if let Some(range) = edit.get("range")
            && let Some(norm) =
                src.encoding
                    .convert_range_clamped(&src.text, range, PositionEncoding::Utf16)
        {
            edit["range"] = norm;
        }
    }
}

fn normalize_code_action(src: &Source, mut action: Value) -> Value {
    let Some(obj) = action.as_object_mut() else {
        return action;
    };
    if src.encoding != PositionEncoding::Utf16 {
        if let Some(diags) = obj.get_mut("diagnostics").and_then(Value::as_array_mut) {
            for diag in diags {
                if let Some(range) = diag.get("range")
                    && let Some(norm) = src.encoding.convert_range_clamped(
                        &src.text,
                        range,
                        PositionEncoding::Utf16,
                    )
                {
                    diag["range"] = norm;
                }
            }
        }
        if let Some(edit) = obj.get_mut("edit").and_then(Value::as_object_mut) {
            let target_key = uri_key(&src.uri);
            if let Some(changes) = edit.get_mut("changes").and_then(Value::as_object_mut) {
                for (uri, edits) in changes {
                    if uri_key(uri) == target_key
                        && let Some(arr) = edits.as_array_mut()
                    {
                        normalize_text_edits(src, arr);
                    }
                }
            }
            if let Some(doc_changes) = edit
                .get_mut("documentChanges")
                .and_then(Value::as_array_mut)
            {
                for change in doc_changes {
                    if change["textDocument"]["uri"]
                        .as_str()
                        .is_some_and(|u| uri_key(u) == target_key)
                        && let Some(arr) = change.get_mut("edits").and_then(Value::as_array_mut)
                    {
                        normalize_text_edits(src, arr);
                    }
                }
            }
        }
    }
    obj.insert("_server".into(), json!(src.server_name));
    action
}

async fn run_code_actions(
    pool: &Pool,
    path: &Path,
    server: Option<&str>,
    args: &Value,
) -> Result<Value> {
    let diagnostics = parse_code_action_diagnostics(args)?;
    let only = parse_code_action_only(args)?;
    let sources = pool.sources(path, server).await?;
    let primary = &sources[0];
    let pos = if args.get("name").is_some() {
        ensure!(
            args.get("line").is_none()
                && args.get("character").is_none()
                && args.get("end_line").is_none()
                && args.get("end_character").is_none(),
            "use name or coordinates"
        );
        let s = symbols::resolve(&primary.outline(pool).await?, string(args, "name")?)?;
        symbols::selection(&s)?
    } else {
        coordinates(primary, args, "")?
    };
    let end = if args.get("end_line").is_some() || args.get("end_character").is_some() {
        coordinates(primary, args, "end_")?
    } else {
        pos.clone()
    };

    let start_byte = primary
        .encoding
        .offset(&primary.text, &pos)
        .ok_or("invalid start position")?;
    let end_byte = primary
        .encoding
        .offset(&primary.text, &end)
        .ok_or("invalid end position")?;
    ensure!(start_byte <= end_byte, "reversed range");

    let multi = sources.len() > 1;
    let mut tasks = tokio::task::JoinSet::new();
    for (idx, src) in sources.iter().cloned().enumerate() {
        let pool = pool.clone();
        let p_pos = if idx == 0 {
            pos.clone()
        } else {
            let Some(p) = src.encoding.position(&src.text, start_byte) else {
                continue;
            };
            p
        };
        let p_end = if idx == 0 {
            end.clone()
        } else {
            let Some(p) = src.encoding.position(&src.text, end_byte) else {
                continue;
            };
            p
        };
        let server_diags = prepare_server_diagnostics(&src, &diagnostics, multi)?;
        let aux_limit = (idx > 0).then_some(Duration::from_secs(5));
        let only = only.clone();
        tasks.spawn(async move {
            let mut params = json!({
                "textDocument": {"uri": src.uri},
                "range": {"start": p_pos, "end": p_end},
                "context": {"diagnostics": server_diags}
            });
            if let Some(only) = only {
                params["context"]["only"] = only;
            }
            let res = src
                .request_with_timeout(&pool, "textDocument/codeAction", params, aux_limit)
                .await;
            (idx, src, res)
        });
    }

    let mut responses = vec![];
    while let Some(joined) = tasks.join_next().await {
        responses.push(joined.map_err(|e| format!("codeAction task failed: {e}"))?);
    }
    responses.sort_by_key(|(idx, _, _)| *idx);

    let mut merged = vec![];
    for (idx, src, res) in responses {
        let data = match res {
            Ok(data) => data,
            Err(err) if idx == 0 => return Err(err),
            Err(_) => continue,
        };
        if let Some(arr) = data.as_array() {
            if multi {
                merged.extend(arr.iter().cloned().map(|a| normalize_code_action(&src, a)));
            } else {
                merged.extend(arr.iter().cloned());
            }
        }
    }
    Ok(Value::Array(merged))
}

async fn hierarchy(
    pool: &Pool,
    src: &Source,
    name: &str,
    args: &Value,
    data: Value,
) -> Result<Value> {
    let steps: &[(&str, &str)] = match name {
        "incoming_calls" => &[("incoming", "callHierarchy/incomingCalls")],
        "outgoing_calls" => &[("outgoing", "callHierarchy/outgoingCalls")],
        _ => &[
            ("supertypes", "typeHierarchy/supertypes"),
            ("subtypes", "typeHierarchy/subtypes"),
        ],
    };
    let direction = args["direction"].as_str().unwrap_or("both");
    ensure!(
        direction == "both" || steps.iter().any(|s| s.0 == direction),
        "invalid direction"
    );
    let mut results = vec![];
    for item in data.as_array().into_iter().flatten() {
        let mut row = json!({"item": item});
        for &(key, method) in steps {
            if direction == "both" || direction == key {
                row[key] = src.request(pool, method, json!({"item": item})).await?;
            }
        }
        results.push(row);
    }
    Ok(Value::Array(results))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_symbol_uses_utf16_and_preserves_crlf() {
        let symbols = json!([{"name":"impl","children":[{"name":"f","range":{
            "start":{"line":1,"character":3},"end":{"line":2,"character":1}
        }}]}]);
        let result = symbols::with_source(
            "//\r\n🦀 fn f() {\r\n}\r\n",
            PositionEncoding::Utf16,
            symbols::resolve(&symbols, "impl/f").unwrap(),
        )
        .unwrap();
        assert_eq!(result["source"], "fn f() {\r\n}");
    }

    #[test]
    fn editor_coordinates_use_the_negotiated_encoding() {
        let mut src = Source {
            server_name: "demo".into(),
            language_id: "rust".into(),
            uri: "file:///x.rs".into(),
            text: Arc::new("x\r\n🦀 fn".into()),
            encoding: PositionEncoding::Utf8,
            group: 1,
            revision: 0,
        };
        let args = json!({"line": 1, "character": 3});
        let utf8 = coordinates(&src, &args, "").unwrap();
        assert_eq!(utf8["character"], 5);
        let symbol = json!({"range": {"start": utf8, "end": {"line": 1, "character": 7}}});
        assert_eq!(
            symbols::with_source(&src.text, src.encoding, symbol).unwrap()["source"],
            "fn"
        );
        src.encoding = PositionEncoding::Utf32;
        assert_eq!(coordinates(&src, &args, "").unwrap()["character"], 2);
    }

    #[test]
    fn name_only_tool_schemas_omit_line_and_character() {
        let tools = list();
        for name in [
            "read_symbol",
            "safe_delete_symbol",
            "replace_symbol_body",
            "insert_before_symbol",
            "insert_after_symbol",
            "diagnostics",
        ] {
            let tool = tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"));
            let props = &tool["inputSchema"]["properties"];
            assert!(
                props.get("line").is_none(),
                "{name} should not declare line"
            );
            assert!(
                props.get("character").is_none(),
                "{name} should not declare character"
            );
            let desc = props["name"]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("missing name description for {name}"));
            assert!(
                !desc.contains("line") && !desc.contains("character"),
                "{name} name description must not mention line/character: {desc}"
            );
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            let requires_name = required.iter().any(|r| r == "name");
            assert_eq!(requires_name, name != "diagnostics", "{name}");
        }
    }

    #[test]
    fn status_and_restart_schemas_match_handlers() {
        let tools = list();
        let status = tools.iter().find(|t| t["name"] == "status").unwrap();
        assert_eq!(
            status["inputSchema"]["properties"]["include_available"]["type"],
            "boolean"
        );
        assert_eq!(
            status["inputSchema"]["properties"]["include_available"]["default"],
            true
        );

        let restart = tools
            .iter()
            .find(|t| t["name"] == "restart_language_server")
            .unwrap();
        let desc = restart["description"].as_str().unwrap();
        assert!(
            desc.contains("path") && desc.contains("server") && desc.contains("Requires"),
            "restart_language_server description should state path or server is required: {desc}"
        );
    }

    #[test]
    fn code_action_input_validation_rejects_malformed_args() {
        assert!(
            parse_code_action_diagnostics(&json!({}))
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_code_action_diagnostics(&json!({"diagnostics": null}))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            parse_code_action_diagnostics(&json!({"diagnostics": [{"message": "ok"}]})).unwrap(),
            vec![json!({"message": "ok"})]
        );
        for bad in [
            json!({"diagnostics": "not-an-array"}),
            json!({"diagnostics": 42}),
            json!({"diagnostics": {}}),
            json!({"diagnostics": ["not-an-object"]}),
            json!({"diagnostics": [null]}),
            json!({"diagnostics": [{"message": "ok"}, 7]}),
        ] {
            assert!(
                parse_code_action_diagnostics(&bad).is_err(),
                "expected error for {bad}"
            );
        }

        assert_eq!(parse_code_action_only(&json!({})).unwrap(), None);
        assert_eq!(
            parse_code_action_only(&json!({"only": null})).unwrap(),
            None
        );
        assert_eq!(
            parse_code_action_only(&json!({"only": ["quickfix", "refactor"]})).unwrap(),
            Some(json!(["quickfix", "refactor"]))
        );
        for bad in [
            json!({"only": "quickfix"}),
            json!({"only": 42}),
            json!({"only": {}}),
            json!({"only": [""]}),
            json!({"only": ["quickfix", ""]}),
            json!({"only": [123]}),
            json!({"only": [null]}),
        ] {
            assert!(
                parse_code_action_only(&bad).is_err(),
                "expected error for {bad}"
            );
        }
    }

    #[test]
    fn code_action_diagnostics_handoff_preserves_attribution_and_encoding() {
        let utf8_src = Source {
            server_name: "uni-utf8".into(),
            language_id: "plaintext".into(),
            uri: "file:///repo/unicode.txt".into(),
            text: Arc::new("🦀 fn".into()),
            encoding: PositionEncoding::Utf8,
            group: 1,
            revision: 0,
        };
        let utf16_src = Source {
            server_name: "uni-utf16".into(),
            encoding: PositionEncoding::Utf16,
            ..utf8_src.clone()
        };

        // Single-server UTF-8 diagnostic handed off to multi-server code_actions keeps native range
        // and is not leaked to the UTF-16 server.
        let single_diag = vec![json!({
            "message": "utf8",
            "range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}},
            "_server": "uni-utf8",
            "_encoding": "utf-8"
        })];
        let for_utf8 = prepare_server_diagnostics(&utf8_src, &single_diag, true).unwrap();
        assert_eq!(for_utf8.len(), 1);
        assert_eq!(
            for_utf8[0]["range"],
            json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}})
        );
        assert!(for_utf8[0].get("_server").is_none());
        assert!(for_utf8[0].get("_encoding").is_none());
        assert!(
            prepare_server_diagnostics(&utf16_src, &single_diag, true)
                .unwrap()
                .is_empty()
        );

        // Multi-server UTF-16-normalized diagnostic converts back to UTF-8 for the UTF-8 server.
        let multi_diag = vec![json!({
            "message": "utf8",
            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 5}},
            "_server": "uni-utf8"
        })];
        let converted = prepare_server_diagnostics(&utf8_src, &multi_diag, false).unwrap();
        assert_eq!(
            converted[0]["range"],
            json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}})
        );

        // Unattributed diagnostic passed to a single non-UTF-16 server is not blindly assumed UTF-16.
        let raw_native = vec![json!({
            "message": "raw",
            "range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}}
        })];
        let kept = prepare_server_diagnostics(&utf8_src, &raw_native, false).unwrap();
        assert_eq!(
            kept[0]["range"],
            json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}})
        );

        // Unattributed diagnostic passed to multi-server code_actions assumes MCP UTF-16 input.
        let raw_utf16 = vec![json!({
            "message": "manual",
            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 5}}
        })];
        let from_utf16 = prepare_server_diagnostics(&utf8_src, &raw_utf16, true).unwrap();
        assert_eq!(
            from_utf16[0]["range"],
            json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}})
        );

        // Invalid _server / _encoding metadata is rejected.
        assert!(prepare_server_diagnostics(&utf8_src, &[json!({"_server": 123})], true).is_err());
        assert!(
            prepare_server_diagnostics(&utf8_src, &[json!({"_encoding": "latin1"})], true).is_err()
        );
    }

    #[test]
    fn multi_server_code_action_normalization_tags_server_and_converts_target_ranges() {
        let utf8_src = Source {
            server_name: "uni-utf8".into(),
            language_id: "plaintext".into(),
            uri: "file:///repo/unicode.txt".into(),
            text: Arc::new("🦀 fn".into()),
            encoding: PositionEncoding::Utf8,
            group: 1,
            revision: 0,
        };
        let utf8_range =
            json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}});
        let utf16_range =
            json!({"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 5}});
        let other_range =
            json!({"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 10}});

        let action = json!({
            "title": "Rename fn",
            "diagnostics": [{"message": "utf8", "range": utf8_range}],
            "edit": {
                "changes": {
                    "file:///repo/unicode.txt": [{"range": utf8_range, "newText": "ok"}],
                    "file:///repo/other.txt": [{"range": other_range, "newText": "x"}]
                },
                "documentChanges": [
                    {
                        "textDocument": {"uri": "file:///repo/unicode.txt", "version": 1},
                        "edits": [{"range": utf8_range, "newText": "ok"}]
                    },
                    {
                        "textDocument": {"uri": "file:///repo/other.txt", "version": 1},
                        "edits": [{"range": other_range, "newText": "x"}]
                    }
                ]
            }
        });

        let normalized = normalize_code_action(&utf8_src, action);
        assert_eq!(normalized["_server"], "uni-utf8");
        assert_eq!(normalized["diagnostics"][0]["range"], utf16_range);
        assert_eq!(
            normalized["edit"]["changes"]["file:///repo/unicode.txt"][0]["range"],
            utf16_range
        );
        assert_eq!(
            normalized["edit"]["changes"]["file:///repo/other.txt"][0]["range"],
            other_range
        );
        assert_eq!(
            normalized["edit"]["documentChanges"][0]["edits"][0]["range"],
            utf16_range
        );
        assert_eq!(
            normalized["edit"]["documentChanges"][1]["edits"][0]["range"],
            other_range
        );
    }
}
