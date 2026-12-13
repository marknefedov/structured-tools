use crate::{
    Result, edits,
    lsp::{PositionEncoding, is_truly_relative, project_file, simplified},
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
        "Show broker PID, language servers, attached editors, position encodings, and available servers.",
    ),
    (
        "restart_language_server",
        "",
        "Restart a headless language server selected by path or server name. Refused while an editor is attached.",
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

    match name {
        "status" | "symbols" | "restart_language_server" => (),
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
            props["name"] = selector;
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
                    item["_server"] = json!(src.server_name);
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

async fn run_code_actions(
    pool: &Pool,
    path: &Path,
    server: Option<&str>,
    args: &Value,
) -> Result<Value> {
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

    let diagnostics = args
        .get("diagnostics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let only = args.get("only").cloned();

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
        let mut server_diags = vec![];
        for d in &diagnostics {
            if d.get("_server")
                .and_then(Value::as_str)
                .is_some_and(|s| s != src.server_name)
            {
                continue;
            }
            let mut clean = d.clone();
            let had_server = clean
                .as_object_mut()
                .and_then(|obj| obj.remove("_server"))
                .is_some();
            if src.encoding != PositionEncoding::Utf16
                && (had_server || sources.len() > 1)
                && clean.get("range").is_some_and(|r| !r.is_null())
            {
                clean["range"] = PositionEncoding::Utf16
                    .convert_range_clamped(&src.text, &clean["range"], src.encoding)
                    .ok_or("invalid diagnostic range")?;
            }
            server_diags.push(clean);
        }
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
            let res = src.request(&pool, "textDocument/codeAction", params).await;
            (idx, res)
        });
    }

    let mut responses = vec![];
    while let Some(joined) = tasks.join_next().await {
        responses.push(joined.map_err(|e| format!("codeAction task failed: {e}"))?);
    }
    responses.sort_by_key(|(idx, _)| *idx);

    let mut merged = vec![];
    for (idx, res) in responses {
        let data = match res {
            Ok(data) => data,
            Err(err) if idx == 0 => return Err(err),
            Err(_) => continue,
        };
        if let Some(arr) = data.as_array() {
            merged.extend(arr.iter().cloned());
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
}
