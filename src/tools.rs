use crate::lsp::Pool;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use url::Url;

const TOOLS: &[(&str, &str, &str)] = &[
    (
        "status",
        "",
        "Show this project's broker PID and live language server PIDs.",
    ),
    (
        "symbols",
        "textDocument/documentSymbol",
        "List symbols defined in a file with ranges and hierarchy.",
    ),
    (
        "read_symbol",
        "textDocument/documentSymbol",
        "Read a unique symbol's source by exact name, including nested declarations.",
    ),
    (
        "find_symbol",
        "workspace/symbol",
        "Search workspace symbols by name. Use path to select the language server.",
    ),
    (
        "definition",
        "textDocument/definition",
        "Locate the definition at a position.",
    ),
    (
        "references",
        "textDocument/references",
        "Find uses of a symbol, including its declaration.",
    ),
    (
        "implementations",
        "textDocument/implementation",
        "Locate implementations of a type or method.",
    ),
    (
        "hover",
        "textDocument/hover",
        "Get type information and documentation at a position.",
    ),
    (
        "rename_preview",
        "textDocument/rename",
        "Preview a workspace rename as LSP edits. Does not write files.",
    ),
];

pub fn known(name: &str) -> bool {
    TOOLS.iter().any(|t| t.0 == name)
}

pub fn list() -> Vec<Value> {
    TOOLS.iter().map(|&(name, _, description)| {
        let mut props = json!({});
        if name != "status" {
            props["path"] = json!({"type":"string","description":"Existing project-relative source file."});
            match name {
                "symbols" => (),
                "read_symbol" => props["name"] = json!({"type":"string","minLength":1}),
                "find_symbol" => props["query"] = json!({"type":"string","minLength":1}),
                _ => {
                    props["line"] = json!({"type":"integer","minimum":0,"description":"Zero-based line."});
                    props["character"] = json!({"type":"integer","minimum":0,"description":"Zero-based UTF-16 column."});
                    if name == "rename_preview" {
                        props["new_name"] = json!({"type":"string","minLength":1});
                    }
                }
            }
        }
        let required = props.as_object().unwrap().keys().collect::<Vec<_>>();
        json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false}})
    }).collect()
}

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
        _ => bail!("no language server configured for .{ext}"),
    };
    let args: &[&str] = match server {
        "pyright-langserver" | "typescript-language-server" => &["--stdio"],
        _ => &[],
    };
    Ok(Language { id, server, args })
}

pub fn file_uri(path: &Path) -> Result<String> {
    Url::from_file_path(path)
        .map(String::from)
        .map_err(|_| anyhow::anyhow!("invalid file path: {}", path.display()))
}

pub struct Query {
    pub method: &'static str,
    pub params: Value,
    pub language: Language,
    pub uri: String,
    pub text: Arc<String>,
}

fn query(root: &Path, name: &str, args: &Value) -> Result<Query> {
    let string = |key: &str| {
        args[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .with_context(|| format!("expected nonempty {key}"))
    };
    let number = |key: &str| {
        args[key]
            .as_u64()
            .filter(|&n| n <= i32::MAX as u64)
            .with_context(|| format!("expected nonnegative integer {key}"))
    };
    let method = TOOLS
        .iter()
        .find(|t| t.0 == name)
        .context("unknown tool")?
        .1;
    let relative = Path::new(string("path")?);
    ensure!(relative.is_relative(), "expected a project-relative path");
    let path = dunce::simplified(root)
        .join(relative)
        .canonicalize()
        .context("resolving file")?;
    ensure!(
        path.starts_with(root) && path.is_file(),
        "expected a file inside the project"
    );
    let language = language(&path)?;
    let uri = file_uri(&path)?;
    let mut params = json!({"textDocument":{"uri":uri}});
    match name {
        "find_symbol" => params = json!({"query":string("query")?}),
        "symbols" | "read_symbol" => (),
        _ => {
            params["position"] = json!({"line":number("line")?,"character":number("character")?});
            if name == "references" {
                params["context"] = json!({"includeDeclaration":true});
            }
            if name == "rename_preview" {
                params["newName"] = json!(string("new_name")?);
            }
        }
    }
    ensure!(
        path.metadata()?.len() <= 4 * 1024 * 1024,
        "source file exceeds 4 MiB"
    );
    let text = std::fs::read_to_string(path)?;
    Ok(Query {
        method,
        params,
        language,
        uri,
        text: Arc::new(text),
    })
}

pub async fn run(pool: &Pool, call: Value) -> Result<Value> {
    let name = call["name"].as_str().context("missing tool name")?;
    if name == "status" {
        return Ok(pool.status());
    }
    let args = &call["arguments"];
    let query = query(&pool.root, name, args)?;
    if name == "read_symbol" {
        let target = args["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("expected nonempty name")?;
        let snapshot = query.text.clone();
        return read_symbol(&snapshot, &pool.request(query).await?, target);
    }
    pool.request(query).await
}

fn read_symbol(text: &str, symbols: &Value, target: &str) -> Result<Value> {
    let mut stack = vec![symbols];
    let mut found = None;
    while let Some(list) = stack.pop() {
        for item in list.as_array().into_iter().flatten() {
            if item["name"] == target {
                ensure!(
                    found.is_none(),
                    "multiple symbols named {target}, use symbols to inspect their ranges"
                );
                found = Some(item);
            }
            if let Some(children) = item.get("children") {
                stack.push(children);
            }
        }
    }
    let item = found.with_context(|| format!("no symbol named {target}"))?;
    let range = item.get("range").unwrap_or(&item["location"]["range"]);
    let start = byte_offset(text, &range["start"]).context("invalid symbol start")?;
    let end = byte_offset(text, &range["end"]).context("invalid symbol end")?;
    let source = text.get(start..end).context("invalid symbol range")?;
    Ok(json!({"name":target,"range":range,"source":source}))
}

fn byte_offset(text: &str, pos: &Value) -> Option<usize> {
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
        units = units.checked_sub(ch.len_utf16())?;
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
        let result = read_symbol("//\r\n🦀 fn f() {\r\n}\r\n", &symbols, "f").unwrap();
        assert_eq!(result["source"], "fn f() {\r\n}");
        assert!(byte_offset("🦀", &json!({"line":0,"character":1})).is_none());
    }

    #[test]
    fn server_groups_share_the_index_but_keep_their_language_id() {
        let js = language(Path::new("x.js")).unwrap();
        let ts = language(Path::new("x.tsx")).unwrap();
        assert_eq!(js.server, ts.server);
        assert_ne!(js.id, ts.id);
    }
}
