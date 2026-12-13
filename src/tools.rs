use crate::{Error, Result, edits, mux::Pool, symbols};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOOLS: &[(&str, &str, &str)] = &[
    (
        "status",
        "",
        "Show broker PID, language servers, attached editors and position encodings.",
    ),
    (
        "restart_language_server",
        "",
        "Restart the language server selected by path when no editor is attached.",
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
        "Search the workspace or current file. Optionally filter by kind and include members and source.",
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
        "List available actions at a range or position. Does not execute commands.",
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
        "Get diagnostics for a file or named symbol.",
    ),
    (
        "rename_preview",
        "textDocument/rename",
        "Preview a workspace rename without writing.",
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

pub fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|&(name, _, description)| schema(name, description))
        .collect()
}

fn schema(name: &str, description: &str) -> Value {
    let string = json!({"type":"string","minLength":1});
    let mut props = json!({});
    let mut required = vec![];
    let mut schema = json!({"type":"object","additionalProperties":false});
    if name != "status" {
        props["path"] = json!({"type":"string","minLength":1,"description":"Project-relative file. Selects language server for workspace queries."});
        required.push("path");
    }
    let selector = json!({"type":"string","minLength":1,"description":"Unique name or parent/child path. Prefix / for an absolute symbol path."});
    match name {
        "status" | "symbols" | "restart_language_server" => (),
        "find_symbol" => {
            props["query"] = string.clone();
            required.push("query");
            props["scope"] =
                json!({"type":"string","enum":["file","workspace"],"default":"workspace"});
            props["kinds"] = json!({"type":"array","items":{"type":"integer","minimum":1,"maximum":26},"description":"LSP SymbolKind numbers"});
            props["depth"] = json!({"type":"integer","minimum":0,"maximum":32,"description":"Levels of children to include"});
            props["include_body"] = json!({"type":"boolean"});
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
                props["content"] = string.clone();
            }
        }
        _ => {
            props["name"] = selector;
            props["line"] = json!({"type":"integer","minimum":0,"description":"Zero-based line"});
            props["character"] =
                json!({"type":"integer","minimum":0,"description":"Zero-based UTF-16 column"});
            schema["oneOf"] = json!([{"required":["name"]},{"required":["line","character"]}]);
            if matches!(name, "rename_preview" | "rename_symbol") {
                props["new_name"] = string.clone();
                required.push("new_name");
            }
            if name == "type_hierarchy" {
                props["direction"] = json!({"type":"string","enum":["both","supertypes","subtypes"],"default":"both"});
            }
            if name == "code_actions" {
                props["end_line"] = props["line"].clone();
                props["end_character"] = props["character"].clone();
                props["diagnostics"] = json!({"type":"array","items":{"type":"object"}});
                props["only"] = json!({"type":"array","items":{"type":"string"}});
            }
        }
    }
    if mutating(name) && name != "restart_language_server" {
        props["dry_run"] = json!({"type":"boolean","description":"Return the proposed WorkspaceEdit without writing."});
    }
    schema["properties"] = props;
    schema["required"] = json!(required);
    json!({"name":name,"description":description,"inputSchema":schema,"annotations":{"readOnlyHint":!mutating(name)}})
}

#[derive(Clone, Copy)]
// The server key is distinct from the LSP language ID. JS and TS, for
// example, belong to the same project index.
pub struct Language {
    pub id: &'static str,
    pub server: &'static str,
    pub args: &'static [&'static str],
}

fn language(path: &Path) -> Result<Language> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let (id, server) = match ext {
        "rs" => ("rust", "rust-analyzer"),
        "go" => ("go", "gopls"),
        "py" | "pyi" => ("python", "pyright-langserver"),
        "ts" | "cts" | "mts" => ("typescript", "typescript-language-server"),
        "tsx" => ("typescriptreact", "typescript-language-server"),
        "js" | "cjs" | "mjs" => ("javascript", "typescript-language-server"),
        "jsx" => ("javascriptreact", "typescript-language-server"),
        "c" => ("c", "clangd"),
        "cc" | "cpp" | "cxx" | "hpp" | "h" | "hh" | "hxx" => ("cpp", "clangd"),
        "zig" => ("zig", "zls"),
        "lua" => ("lua", "lua-language-server"),
        _ => return Err(format!("no language server configured for .{ext}").into()),
    };
    let args: &[&str] = match server {
        "pyright-langserver" | "typescript-language-server" => &["--stdio"],
        _ => &[],
    };
    Ok(Language { id, server, args })
}

pub fn simplified(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(s) = path.to_str()
        && let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Path::new(rest);
    }
    path
}

fn push_percent_encoded(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'_'
                    | b'.'
                    | b'~'
                    | b':'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'@'
            )
        {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

pub fn file_uri(path: &Path) -> Result<String> {
    let path = simplified(path);
    ensure!(path.is_absolute(), "invalid file path: {}", path.display());
    let mut uri = String::from("file://");
    #[cfg(windows)]
    {
        let s = path
            .to_str()
            .ok_or_else(|| format!("invalid file path: {}", path.display()))?;
        let bytes = s.as_bytes();
        ensure!(
            bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':'),
            "invalid file path: {}",
            path.display()
        );
        uri.push('/');
        uri.push((bytes[0] as char).to_ascii_lowercase());
        uri.push(':');
        push_percent_encoded(&mut uri, s[2..].replace('\\', "/").as_bytes());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        push_percent_encoded(&mut uri, path.as_os_str().as_bytes());
    }
    Ok(uri)
}

pub fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("file://"))
        .map(|_| &uri[7..])?
        .split(['?', '#'])
        .next()?;
    let (host, raw) = rest.split_once('/')?;
    if (!host.is_empty() && !host.eq_ignore_ascii_case("localhost")) || raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() + 1);
    #[cfg(unix)]
    decoded.push(b'/');
    let mut i = 0;
    while i < bytes.len() {
        let b = if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)? as u8;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)? as u8;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            bytes[i - 1]
        };
        if b == 0 {
            return None;
        }
        decoded.push(b);
    }
    #[cfg(windows)]
    {
        let s = String::from_utf8(decoded).ok()?;
        let b = s.as_bytes();
        if !b.first().is_some_and(u8::is_ascii_alphabetic)
            || b.get(1) != Some(&b':')
            || b.get(2) != Some(&b'/')
        {
            return None;
        }
        Some(PathBuf::from(s.replace('/', "\\")))
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
    }
}

// A worktree may be opened through a symlink, junction or a different
// spelling of the drive. Preserve the editor URI on the wire, but key the
// existing local document by the same canonical path as the MCP snapshot.
pub fn uri_key(uri: &str) -> String {
    if let Some(path) = file_path(uri)
        && let Ok(path) = path.canonicalize()
        && let Ok(key) = file_uri(&path)
    {
        return key;
    }
    normalize_drive(uri)
}

// rust-analyzer lowercases drive letters. Editors also use percent-encoded colons.
fn normalize_drive(uri: &str) -> String {
    #[cfg(windows)]
    if let Some(rest) = uri.strip_prefix("file:///")
        && let Some(drive) = rest.chars().next().filter(char::is_ascii_alphabetic)
        && let Some(path) = rest[1..]
            .strip_prefix(':')
            .or_else(|| rest[1..].strip_prefix("%3A"))
            .or_else(|| rest[1..].strip_prefix("%3a"))
    {
        return format!("file:///{}:{path}", drive.to_ascii_lowercase());
    }
    uri.to_owned()
}

#[derive(Clone)]
pub struct Source {
    pub language: Language,
    pub uri: String,
    pub text: Arc<String>,
    pub group: u64,
    pub revision: u64,
    pub encoding: String,
}

pub struct Query {
    pub method: &'static str,
    pub params: Value,
    pub source: Source,
}

pub fn project_file(root: &Path, path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .map_err(|e| Error::from(e).context("resolving file"))?;
    ensure!(
        path.starts_with(root) && path.is_file(),
        "expected a file inside the project"
    );
    ensure!(
        path.metadata()?.len() <= 4 * 1024 * 1024,
        "source file exceeds 4 MiB"
    );
    Ok(path)
}

pub fn uri_path(root: &Path, uri: &str) -> Result<PathBuf> {
    let path = file_path(uri).ok_or("expected local file URI")?;
    project_file(root, &path)
}

impl Source {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            language: language(path)?,
            uri: file_uri(path)?,
            text: Arc::new(std::fs::read_to_string(path)?),
            group: 0,
            revision: 0,
            encoding: "utf-16".into(),
        })
    }
    pub async fn request(&self, pool: &Pool, method: &'static str, params: Value) -> Result<Value> {
        pool.request(Query {
            method,
            params,
            source: self.clone(),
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
    Ok(json!({"line":number("line")?,"character":number("character")?}))
}

fn coordinates(src: &Source, args: &Value, prefix: &str) -> Result<Value> {
    let mut pos = position(args, prefix)?;
    if src.encoding != "utf-16" {
        let at = encoded_offset(&src.text, &pos, "utf-16").ok_or("invalid UTF-16 position")?;
        let line = src.text[..at].rsplit('\n').next().unwrap();
        pos["character"] = match src.encoding.as_str() {
            "utf-8" => json!(line.len()),
            "utf-32" => json!(line.chars().count()),
            _ => return Err("unknown position encoding".into()),
        };
    }
    Ok(pos)
}

pub async fn run(pool: &Pool, call: Value) -> Result<Value> {
    let name = string(&call, "name")?;
    let method = TOOLS.iter().find(|t| t.0 == name).ok_or("unknown tool")?.1;
    if name == "status" {
        return pool.status().await;
    }
    let args = &call["arguments"];
    let _guard = if mutating(name) {
        ensure!(
            args.get("dry_run").is_none_or(Value::is_boolean),
            "expected boolean dry_run"
        );
        Some(pool.edits.lock().await)
    } else {
        None
    };
    let relative = Path::new(string(args, "path")?);
    ensure!(relative.is_relative(), "expected a project-relative path");
    let path = project_file(&pool.root, &simplified(&pool.root).join(relative))?;
    if name == "restart_language_server" {
        return pool.restart(&language(&path)?).await;
    }
    let src = pool.source(&path).await?;
    match name {
        "symbols" => return src.outline(pool).await,
        "find_symbol" => return symbols::search(pool, &src, string(args, "query")?, args).await,
        _ => (),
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
    if name == "diagnostics" {
        let data = src.request(pool, method, params).await?;
        let mut items = data
            .get("items")
            .unwrap_or(&data)
            .as_array()
            .ok_or("expected diagnostic items")?
            .clone();
        if let Some(s) = symbol {
            items.retain(|d| symbols::intersects(&s["range"], &d["range"]));
        }
        return Ok(Value::Array(items));
    }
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
            return symbols::with_source(&src.text, &src.encoding, s);
        }
        return edits::structural(pool, &src, name, &s, args).await;
    }
    let pos = if let Some(s) = &symbol {
        symbols::selection(s)?
    } else {
        coordinates(&src, args, "")?
    };
    if name == "code_actions" {
        let end = if args.get("end_line").is_some() || args.get("end_character").is_some() {
            coordinates(&src, args, "end_")?
        } else {
            pos.clone()
        };
        params["range"] = json!({"start":pos,"end":end});
        params["context"] =
            json!({"diagnostics":args.get("diagnostics").cloned().unwrap_or(json!([]))});
        if let Some(only) = args.get("only") {
            params["context"]["only"] = only.clone();
        }
    } else {
        params["position"] = pos;
    }
    if matches!(name, "references" | "referencing_symbols") {
        params["context"] = json!({"includeDeclaration":name=="references"});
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
        })
        .await?;
    match name {
        "rename_symbol" => edits::apply(pool, &src, data, args, started, version).await,
        "referencing_symbols" => symbols::enclosing(pool, data).await,
        "incoming_calls" | "outgoing_calls" | "type_hierarchy" => {
            hierarchy(pool, &src, name, args, data).await
        }
        _ => Ok(data),
    }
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
        let mut row = json!({"item":item});
        for &(key, method) in steps {
            if direction == "both" || direction == key {
                row[key] = src.request(pool, method, json!({"item":item})).await?;
            }
        }
        results.push(row);
    }
    Ok(Value::Array(results))
}

pub fn encoded_offset(text: &str, pos: &Value, encoding: &str) -> Option<usize> {
    let line = usize::try_from(pos["line"].as_u64()?).ok()?;
    let mut units = usize::try_from(pos["character"].as_u64()?).ok()?;
    let mut offset = if line == 0 {
        0
    } else {
        text.match_indices('\n').nth(line - 1)?.0 + 1
    };
    for ch in text[offset..].chars() {
        if units == 0 {
            break;
        }
        if ch == '\r' || ch == '\n' {
            return None;
        }
        units = units.checked_sub(match encoding {
            "utf-8" => ch.len_utf8(),
            "utf-16" => ch.len_utf16(),
            "utf-32" => 1,
            _ => return None,
        })?;
        offset += ch.len_utf8();
    }
    (units == 0).then_some(offset)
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
            "utf-16",
            symbols::resolve(&symbols, "impl/f").unwrap(),
        )
        .unwrap();
        assert_eq!(result["source"], "fn f() {\r\n}");
        assert!(encoded_offset("🦀", &json!({"line":0,"character":1}), "utf-16").is_none());
    }

    #[test]
    fn editor_coordinates_use_the_negotiated_encoding() {
        let mut src = Source {
            language: language(Path::new("x.rs")).unwrap(),
            uri: "file:///x.rs".into(),
            text: Arc::new("x\r\n🦀 fn".into()),
            encoding: "utf-8".into(),
            group: 1,
            revision: 0,
        };
        let args = json!({"line":1,"character":3});
        let utf8 = coordinates(&src, &args, "").unwrap();
        assert_eq!(utf8["character"], 5);
        let symbol = json!({"range":{"start":utf8,"end":{"line":1,"character":7}}});
        assert_eq!(
            symbols::with_source(&src.text, &src.encoding, symbol).unwrap()["source"],
            "fn"
        );
        src.encoding = "utf-32".into();
        assert_eq!(coordinates(&src, &args, "").unwrap()["character"], 2);
    }
    #[test]
    fn server_groups_share_the_index_but_keep_their_language_id() {
        let js = language(Path::new("x.js")).unwrap();
        let ts = language(Path::new("x.tsx")).unwrap();
        assert_eq!(js.server, ts.server);
        assert_ne!(js.id, ts.id);
    }

    #[test]
    fn file_uri_round_trips_and_rejects_non_local() {
        let sample = if cfg!(windows) {
            Path::new(r"C:\my project\🦀\lib.rs")
        } else {
            Path::new("/my project/🦀/lib.rs")
        };
        let uri = file_uri(sample).unwrap();
        assert!(uri.contains("my%20project/%F0%9F%A6%80/lib.rs"), "{uri}");
        assert_eq!(file_path(&uri).unwrap(), sample);
        assert!(file_path("https://example.com/lib.rs").is_none());
        assert!(file_path("file://remote/share/lib.rs").is_none());
        assert!(file_path("file:////remote/share/lib.rs").is_none());
        #[cfg(windows)]
        {
            assert_eq!(
                file_path("file:///C%3A/my%20project/l%69b.rs").unwrap(),
                Path::new(r"C:\my project\lib.rs")
            );
            assert_eq!(simplified(Path::new(r"\\?\C:\foo")), Path::new(r"C:\foo"));
        }
    }
}
