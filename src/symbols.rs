//! Normalize both hierarchical DocumentSymbol and flat SymbolInformation replies.
use crate::{
    mux::Pool,
    tools::{Source, encoded_offset, uri_path},
};
use anyhow::{Context, Result, ensure};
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
        let mut row = json!({"name":name,"name_path":path,"kind":item["kind"],
            "range":item.get("range").unwrap_or(&item["location"]["range"]),
            "selectionRange":item["selectionRange"]});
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
    let mut found = rows(list).into_iter().filter(|s| matches(s, target));
    let item = found
        .next()
        .with_context(|| format!("no symbol named {target}"))?;
    ensure!(
        found.next().is_none(),
        "multiple symbols named {target}, use a unique parent/child path"
    );
    Ok(item)
}

pub fn selection(s: &Value) -> Result<Value> {
    let start = s["selectionRange"]
        .get("start")
        .unwrap_or(&s["range"]["start"]);
    coord(start).context("missing symbol position")?;
    Ok(start.clone())
}

pub fn with_source(text: &str, encoding: &str, mut symbol: Value) -> Result<Value> {
    let start = encoded_offset(text, &symbol["range"]["start"], encoding)
        .context("invalid symbol start")?;
    let end =
        encoded_offset(text, &symbol["range"]["end"], encoding).context("invalid symbol end")?;
    symbol["source"] = json!(text.get(start..end).context("invalid symbol range")?);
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
    contains(range, inner)
        || (coord(&range["start"]) < coord(&inner["end"])
            && coord(&inner["start"]) < coord(&range["end"]))
}

fn enrich(src: &Source, rows: &[Value], mut row: Value, depth: u64, body: bool) -> Result<Value> {
    row["uri"] = json!(src.uri);
    if body {
        row = with_source(&src.text, &src.encoding, row)?;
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

pub async fn search(pool: &Pool, src: &Source, query: &str, args: &Value) -> Result<Value> {
    let scope = args["scope"].as_str().unwrap_or("workspace");
    ensure!(matches!(scope, "file" | "workspace"), "invalid scope");
    let depth = args["depth"].as_u64().unwrap_or(0);
    ensure!(depth <= 32, "depth exceeds 32");
    let body = args["include_body"] == true;
    let kind = |s: &Value| {
        args["kinds"]
            .as_array()
            .is_none_or(|k| k.contains(&s["kind"]))
    };
    let mut result = vec![];
    if scope == "file" {
        let rows = rows(&src.outline(pool).await?);
        for s in &rows {
            if kind(s)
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
            }
        }
    } else {
        let leaf = query.rsplit('/').next().unwrap();
        let data = src
            .request(pool, "workspace/symbol", json!({"query":leaf}))
            .await?;
        if !body && depth == 0 && !query.contains('/') && args.get("kinds").is_none() {
            return Ok(data);
        }
        let mut cache = HashMap::new();
        for hit in data.as_array().into_iter().flatten().filter(|s| kind(s)) {
            if !body && depth == 0 && !query.contains('/') {
                result.push(hit.clone());
                continue;
            }
            let Some(uri) = hit["location"]["uri"].as_str() else {
                continue;
            };
            if !cache.contains_key(uri) {
                let Ok(path) = uri_path(&pool.root, uri) else {
                    continue;
                };
                let source = pool.source(&path).await?;
                ensure!(
                    source.group == src.group,
                    "symbol belongs to another workspace session"
                );
                let outline = rows(&source.outline(pool).await?);
                cache.insert(uri, (source, outline));
            }
            let (source, outline) = &cache[uri];
            for s in outline.iter().filter(|s| {
                s["name"] == hit["name"]
                    && (!query.contains('/') || matches(s, query))
                    && contains(&s["range"], &hit["location"]["range"])
            }) {
                result.push(enrich(source, outline, s.clone(), depth, body)?);
            }
        }
    }
    Ok(Value::Array(result))
}

pub async fn enclosing(pool: &Pool, locations: Value) -> Result<Value> {
    let mut cache = HashMap::new();
    let mut result = vec![];
    for loc in locations.as_array().into_iter().flatten() {
        let uri = loc["uri"].as_str().context("missing reference URI")?;
        if !cache.contains_key(uri) {
            let mut outline = vec![];
            if let Ok(path) = uri_path(&pool.root, uri)
                && let Ok(source) = pool.source(&path).await
            {
                outline = rows(&source.outline(pool).await?);
            }
            cache.insert(uri, outline);
        }
        let mut best: Option<&Value> = None;
        for s in &cache[uri] {
            if contains(&s["range"], &loc["range"])
                && best.is_none_or(|b| contains(&b["range"], &s["range"]))
            {
                best = Some(s);
            }
        }
        result.push(json!({"location":loc,"symbol":best}));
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
        assert!(resolve(&list, "f").is_err());
        assert_eq!(resolve(&list, "/A/f").unwrap()["name_path"], "A/f");
        assert!(resolve(&list, "/f").is_err());
    }
}
