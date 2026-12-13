//! Normalize both hierarchical DocumentSymbol and flat SymbolInformation replies.
use crate::{
    Result,
    lsp::{PositionEncoding, uri_path},
    mux::Pool,
    tools::Source,
};
use serde_json::{Value, json};
use std::collections::HashMap;

fn flatten(list: &Value, parent: &str, out: &mut Vec<Value>) {
    for item in list.as_array().into_iter().flatten() {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let prefix = item["containerName"].as_str().unwrap_or(parent);
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let mut row = json!({
            "name": name,
            "name_path": path,
            "kind": item["kind"],
            "range": item.get("range").unwrap_or(&item["location"]["range"]),
            "selectionRange": item["selectionRange"],
        });
        if let Some(uri) = item["location"].get("uri") {
            row["uri"] = uri.clone();
        }
        out.push(row);
        flatten(&item["children"], &path, out);
    }
}

fn rows(list: &Value) -> Vec<Value> {
    let mut out = vec![];
    flatten(list, "", &mut out);
    out
}

fn matches(item: &Value, target: &str) -> bool {
    let path = item["name_path"].as_str().unwrap();
    if let Some(full) = target.strip_prefix('/') {
        return path == full;
    }
    path == target || path.strip_suffix(target).is_some_and(|p| p.ends_with('/'))
}

pub fn resolve(list: &Value, target: &str) -> Result<Value> {
    let found: Vec<Value> = rows(list)
        .into_iter()
        .filter(|s| matches(s, target))
        .collect();
    let Some(first) = found.first() else {
        return Err(format!("no symbol named {target}").into());
    };
    if found.len() > 1 {
        let candidates: Vec<_> = found
            .iter()
            .take(10)
            .filter_map(|s| s["name_path"].as_str())
            .map(|p| format!("/{p}"))
            .collect();
        return Err(format!(
            "multiple symbols named {target}; use a unique parent/child path (candidates: {})",
            candidates.join(", ")
        )
        .into());
    }
    Ok(first.clone())
}

pub fn selection(s: &Value) -> Result<Value> {
    let start = s["selectionRange"]
        .get("start")
        .unwrap_or(&s["range"]["start"]);
    coord(start).ok_or("missing symbol position")?;
    Ok(start.clone())
}

pub fn with_source(text: &str, encoding: PositionEncoding, mut symbol: Value) -> Result<Value> {
    let start_pos = &symbol["range"]["start"];
    let end_pos = &symbol["range"]["end"];
    let start = encoding
        .offset(text, start_pos)
        .ok_or("invalid symbol start")?;
    let end = encoding.offset(text, end_pos).ok_or("invalid symbol end")?;
    ensure!(
        start <= end && coord(start_pos) <= coord(end_pos),
        "invalid symbol range"
    );
    symbol["source"] = json!(text.get(start..end).ok_or("invalid symbol range")?);
    Ok(symbol)
}

fn coord(p: &Value) -> Option<(u64, u64)> {
    Some((p["line"].as_u64()?, p["character"].as_u64()?))
}

pub fn contains(range: &Value, inner: &Value) -> bool {
    if let (Some(a), Some(b), Some(c), Some(d)) = (
        coord(&range["start"]),
        coord(&range["end"]),
        coord(&inner["start"]),
        coord(&inner["end"]),
    ) {
        a <= c && c <= d && d <= b
    } else {
        false
    }
}

pub fn intersects(range: &Value, inner: &Value) -> bool {
    if let (Some(rs), Some(re), Some(is), Some(ie)) = (
        coord(&range["start"]),
        coord(&range["end"]),
        coord(&inner["start"]),
        coord(&inner["end"]),
    ) {
        if rs > re || is > ie {
            return false;
        }
        (rs <= is && ie <= re) || (rs < ie && is < re)
    } else {
        false
    }
}

fn enrich(src: &Source, rows: &[Value], mut row: Value, depth: u64, body: bool) -> Result<Value> {
    row["uri"] = json!(src.uri);
    if body {
        row = with_source(&src.text, src.encoding, row)?;
    }
    if depth > 0 {
        let path = row["name_path"].as_str().unwrap();
        let children = rows
            .iter()
            .filter(|s| {
                s["name_path"]
                    .as_str()
                    .unwrap()
                    .rsplit_once('/')
                    .is_some_and(|(p, _)| p == path)
                    && contains(&row["range"], &s["range"])
            })
            .map(|s| enrich(src, rows, s.clone(), depth - 1, body))
            .collect::<Result<Vec<_>>>()?;
        row["children"] = Value::Array(children);
    }
    Ok(row)
}

fn parse_kinds(raw: Option<&Value>) -> Result<Option<Vec<u64>>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let arr = val.as_array().ok_or("kinds must be an array")?;
    let mut kinds = Vec::with_capacity(arr.len());
    for item in arr {
        let num = if let Some(n) = item.as_u64() {
            ensure!((1..=26).contains(&n), "SymbolKind number must be 1..=26");
            n
        } else if let Some(name) = item.as_str() {
            match name
                .to_ascii_lowercase()
                .replace(['_', '-', ' '], "")
                .as_str()
            {
                "file" => 1,
                "module" => 2,
                "namespace" => 3,
                "package" => 4,
                "class" => 5,
                "method" => 6,
                "property" => 7,
                "field" => 8,
                "constructor" => 9,
                "enum" => 10,
                "interface" => 11,
                "function" => 12,
                "variable" => 13,
                "constant" => 14,
                "string" => 15,
                "number" => 16,
                "boolean" => 17,
                "array" => 18,
                "object" => 19,
                "key" => 20,
                "null" => 21,
                "enummember" => 22,
                "struct" => 23,
                "event" => 24,
                "operator" => 25,
                "typeparameter" => 26,
                _ => return Err(format!("unknown SymbolKind {name:?}").into()),
            }
        } else {
            return Err("kinds entries must be integer 1..=26 or symbol kind names".into());
        };
        kinds.push(num);
    }
    Ok(Some(kinds))
}

pub async fn search(
    pool: &Pool,
    src: Option<&Source>,
    server: Option<&str>,
    query: &str,
    args: &Value,
) -> Result<Value> {
    let scope = args["scope"].as_str().unwrap_or("workspace");
    ensure!(matches!(scope, "file" | "workspace"), "invalid scope");
    let depth = args["depth"].as_u64().unwrap_or(0);
    ensure!(depth <= 32, "depth exceeds 32");
    let limit = match args.get("limit") {
        Some(v) => {
            let n = v
                .as_u64()
                .filter(|&n| (1..=500).contains(&n))
                .ok_or("limit must be 1..=500")?;
            n as usize
        }
        None => 100,
    };
    let body = args["include_body"] == true;
    let kinds = parse_kinds(args.get("kinds"))?;
    let kind_ok = |s: &Value| {
        kinds
            .as_ref()
            .is_none_or(|k| s["kind"].as_u64().is_some_and(|n| k.contains(&n)))
    };

    let mut result = vec![];
    if scope == "file" {
        let src = src.ok_or("scope \"file\" requires path")?;
        let rows = rows(&src.outline(pool).await?);
        for s in &rows {
            if kind_ok(s)
                && (if query.contains('/') {
                    matches(s, query)
                } else {
                    s["name"]
                        .as_str()
                        .unwrap()
                        .to_lowercase()
                        .contains(&query.to_lowercase())
                })
            {
                result.push(enrich(src, &rows, s.clone(), depth, body)?);
                if result.len() >= limit {
                    break;
                }
            }
        }
        return Ok(Value::Array(result));
    }

    let sources = match src {
        Some(s) => vec![s.clone()],
        None => pool.workspace_sources(server).await?,
    };
    let leaf = query.rsplit('/').next().unwrap();
    let multi_source = sources.len() > 1;
    let mut cache: HashMap<(u64, String), (Source, Vec<Value>)> = HashMap::new();
    let mut succeeded = false;
    let mut first_err = None;

    for s in sources {
        if result.len() >= limit {
            break;
        }
        let data = match s
            .request(pool, "workspace/symbol", json!({"query": leaf}))
            .await
        {
            Ok(d) => {
                succeeded = true;
                d
            }
            Err(e) if multi_source => {
                first_err.get_or_insert(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        if !body && depth == 0 && !query.contains('/') && kinds.is_none() && !multi_source {
            let mut arr = data.as_array().cloned().unwrap_or_default();
            arr.truncate(limit);
            return Ok(Value::Array(arr));
        }
        for hit in data.as_array().into_iter().flatten().filter(|h| kind_ok(h)) {
            if result.len() >= limit {
                break;
            }
            if !body && depth == 0 && !query.contains('/') {
                result.push(hit.clone());
                continue;
            }
            let Some(uri) = hit["location"]["uri"].as_str() else {
                continue;
            };
            let cache_key = (s.group, uri.to_owned());
            if !cache.contains_key(&cache_key) {
                let Ok(path) = uri_path(&pool.root, uri) else {
                    continue;
                };
                let Ok(source) = pool.source_in_group(&path, s.group).await else {
                    continue;
                };
                let Ok(raw_outline) = source.outline(pool).await else {
                    continue;
                };
                cache.insert(cache_key.clone(), (source, rows(&raw_outline)));
            }
            let (source, outline) = &cache[&cache_key];
            for item in outline.iter().filter(|item| {
                item["name"] == hit["name"]
                    && (!query.contains('/') || matches(item, query))
                    && contains(&item["range"], &hit["location"]["range"])
            }) {
                result.push(enrich(source, outline, item.clone(), depth, body)?);
                if result.len() >= limit {
                    break;
                }
            }
        }
    }
    if !succeeded && let Some(err) = first_err {
        return Err(err);
    }
    Ok(Value::Array(result))
}

pub async fn enclosing(pool: &Pool, group: u64, locations: Value) -> Result<Value> {
    let mut cache = HashMap::new();
    let mut result = vec![];
    for loc in locations.as_array().into_iter().flatten() {
        let uri = loc["uri"].as_str().ok_or("missing reference URI")?;
        if !cache.contains_key(uri) {
            let mut outline = vec![];
            if let Ok(path) = uri_path(&pool.root, uri)
                && let Ok(source) = pool.source_in_group(&path, group).await
                && let Ok(raw) = source.outline(pool).await
            {
                outline = rows(&raw);
            }
            cache.insert(uri.to_owned(), outline);
        }
        let mut best: Option<&Value> = None;
        for s in &cache[uri] {
            if contains(&s["range"], &loc["range"])
                && best.is_none_or(|b| contains(&b["range"], &s["range"]))
            {
                best = Some(s);
            }
        }
        result.push(json!({"location": loc, "symbol": best}));
    }
    Ok(Value::Array(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_and_absolute_paths() {
        let list =
            json!([{"name":"A","children":[{"name":"f"}]},{"name":"B","children":[{"name":"f"}]}]);
        let err = resolve(&list, "f").unwrap_err().to_string();
        assert!(err.contains("/A/f") && err.contains("/B/f"), "{err}");
        assert_eq!(resolve(&list, "/A/f").unwrap()["name_path"], "A/f");
        assert!(resolve(&list, "/f").is_err());
    }

    #[test]
    fn parses_numeric_and_named_kinds() {
        let parsed = parse_kinds(Some(&json!(["Function", "struct", 5])))
            .unwrap()
            .unwrap();
        assert_eq!(parsed, vec![12, 23, 5]);
        assert!(parse_kinds(Some(&json!([0]))).is_err());
        assert!(parse_kinds(Some(&json!(["nonsense"]))).is_err());
    }

    #[test]
    fn with_source_clamps_past_eol_accepts_exclusive_eof_and_rejects_invalid() {
        let sym = |start_l: u32, start_c: u32, end_l: u32, end_c: u32| {
            json!({
                "name": "f",
                "range": {
                    "start": {"line": start_l, "character": start_c},
                    "end": {"line": end_l, "character": end_c}
                }
            })
        };
        // Past-EOL character clamps before \r\n and at EOF.
        assert_eq!(
            with_source(
                "fn f() {}\r\nfn g() {}",
                PositionEncoding::Utf16,
                sym(0, 0, 0, u32::MAX)
            )
            .unwrap()["source"],
            "fn f() {}"
        );
        assert_eq!(
            with_source(
                "fn f() {}\nfn g() {}",
                PositionEncoding::Utf16,
                sym(1, 0, 1, u32::MAX)
            )
            .unwrap()["source"],
            "fn g() {}"
        );
        // Exclusive EOF {line: line_count, character: 0} without trailing \n.
        assert_eq!(
            with_source(
                "fn f() {}\nfn g() {}",
                PositionEncoding::Utf16,
                sym(1, 0, 2, 0)
            )
            .unwrap()["source"],
            "fn g() {}"
        );
        // Reject mid-surrogate-pair (UTF-16), mid-UTF-8-char (UTF-8), inverted, and out-of-range lines.
        assert!(with_source("🦀 fn", PositionEncoding::Utf16, sym(0, 1, 0, 4)).is_err());
        assert!(with_source("🦀 fn", PositionEncoding::Utf8, sym(0, 2, 0, 4)).is_err());
        assert!(with_source("abc", PositionEncoding::Utf16, sym(0, 2, 0, 1)).is_err());
        assert!(with_source("abc", PositionEncoding::Utf16, sym(0, 10, 0, 5)).is_err());
        assert!(with_source("abc", PositionEncoding::Utf16, sym(1, 0, 0, 3)).is_err());
        assert!(with_source("abc", PositionEncoding::Utf16, sym(5, 0, 5, 1)).is_err());
    }

    #[test]
    fn intersects_handles_valid_and_malformed_ranges() {
        let r = |sl: u32, sc: u32, el: u32, ec: u32| json!({"start":{"line":sl,"character":sc},"end":{"line":el,"character":ec}});
        // Overlapping and contained ranges.
        assert!(intersects(&r(0, 0, 0, 5), &r(0, 3, 0, 8)));
        assert!(intersects(&r(0, 3, 0, 8), &r(0, 0, 0, 5)));
        assert!(intersects(&r(0, 0, 2, 0), &r(0, 5, 1, 2)));
        assert!(intersects(&r(0, 0, 0, 5), &r(0, 5, 0, 5)));
        assert!(intersects(&r(0, 5, 0, 5), &r(0, 5, 0, 5)));
        // Touching half-open and disjoint ranges do not intersect.
        assert!(!intersects(&r(0, 0, 0, 5), &r(0, 5, 0, 10)));
        assert!(!intersects(&r(0, 5, 0, 10), &r(0, 0, 0, 5)));
        assert!(!intersects(&r(0, 0, 0, 3), &r(0, 5, 0, 8)));
        assert!(!intersects(&r(0, 5, 0, 8), &r(0, 0, 0, 3)));
        // Reversed ranges must return false.
        assert!(!intersects(&r(0, 5, 0, 2), &r(0, 3, 0, 4)));
        assert!(!intersects(&r(0, 2, 0, 8), &r(0, 7, 0, 3)));
        // Missing or malformed start/end coordinates must return false (never None < Some(_)).
        let missing_start = json!({"end":{"line":0,"character":5}});
        let missing_end = json!({"start":{"line":0,"character":0}});
        let bad_types = json!({"start":{"line":"0","character":0},"end":{"line":0,"character":5}});
        let negative = json!({"start":{"line":-1,"character":0},"end":{"line":0,"character":5}});
        assert!(!intersects(&missing_start, &r(0, 0, 0, 5)));
        assert!(!intersects(&r(0, 0, 0, 5), &missing_start));
        assert!(!intersects(&missing_start, &missing_start));
        assert!(!intersects(&missing_end, &r(0, 0, 0, 5)));
        assert!(!intersects(&bad_types, &r(0, 0, 0, 5)));
        assert!(!intersects(&negative, &r(0, 0, 0, 5)));
        assert!(!intersects(&Value::Null, &r(0, 0, 0, 5)));
    }
}
