use crate::{Result, lsp::*, mux::Pool, tools::*};
use serde_json::{Value as V, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};
use std::path::{Component, Path};
fn flatten(list: &V, parent: &str, out: &mut Vec<V>) {
    for s in items(list).iter().filter(|s| s["name"].is_string()) {
        let name = s["name"].as_str().unwrap();
        let prefix = s["containerName"].as_str().unwrap_or(parent);
        let sep = if prefix.is_empty() { "" } else { "/" };
        let path = format!("{prefix}{sep}{name}");
        let loc = &s["location"];
        let mut row = json!({"name":name,"name_path":path,"kind":s["kind"],
            "range":s.get("range").unwrap_or(&loc["range"]), "selectionRange":s["selectionRange"]});
        if let Some(uri) = loc.get("uri") {
            row["uri"] = uri.clone();
        }
        out.push(row);
        flatten(&s["children"], &path, out);
    }
}
pub(crate) fn rows(list: &V) -> Vec<V> {
    let mut out = vec![];
    flatten(list, "", &mut out);
    out
}
fn matches(s: &V, q: &str) -> bool {
    let path = s["name_path"].as_str().unwrap();
    match q.strip_prefix('/') {
        Some(full) => path == full,
        None => path == q || path.ends_with(&format!("/{q}")),
    }
}
// Servers may put a qualifier in the symbol name itself, e.g. clangd's
// "Foo::bar" or gopls's "(Foo).Bar", instead of returning nested symbols.
pub(crate) fn leaf(name: &str) -> &str {
    let last = name.rsplit('/').next().unwrap_or(name);
    let last = last.rsplit("::").next().unwrap_or(last);
    last.rsplit_once(").").map_or(last, |(_, method)| method)
}

pub(crate) fn resolve_rows(list: &[V], target: &str, allow_short: bool) -> Reply {
    let mut hits: Vec<_> = list
        .iter()
        .filter(|s| matches(s, target))
        .take(10)
        .collect();
    if hits.is_empty() && allow_short && !target.contains('/') {
        hits.extend(
            list.iter()
                .filter(|s| s["name"].as_str().is_some_and(|name| leaf(name) == target))
                .take(10),
        );
    }
    if hits.len() > 1 {
        let path = |s: &&V| format!("/{}", s["name_path"].as_str().unwrap());
        let names = hits.iter().map(path).collect::<Vec<_>>().join(", ");
        let hint = format!("use a unique parent/child path (candidates: {names})");
        return Err(format!("multiple symbols named {target}; {hint}").into());
    }
    let hit = hits
        .first()
        .ok_or_else(|| format!("no symbol named {target}"))?;
    Ok((*hit).clone())
}
type Pos = (u64, u64);
pub(crate) fn coord(p: &V) -> Option<Pos> {
    Some((p["line"].as_u64()?, p["character"].as_u64()?))
}
fn bounds(r: &V) -> Option<(Pos, Pos)> {
    let (a, b) = (coord(&r["start"])?, coord(&r["end"])?);
    (a <= b).then_some((a, b))
}
pub fn contains(range: &V, inner: &V) -> bool {
    matches!((bounds(range), bounds(inner)), (Some((a, b)), Some((c, d))) if a <= c && d <= b)
}
pub fn intersects(range: &V, inner: &V) -> bool {
    matches!((bounds(range), bounds(inner)), (Some((a, b)), Some((c, d))) if (a <= c && d <= b) || (a < d && c < b))
}
pub fn selection(s: &V) -> Reply {
    let name = &s["selectionRange"];
    let p = name.get("start").unwrap_or(&s["range"]["start"]);
    coord(p).ok_or("missing symbol position")?;
    Ok(p.clone())
}
pub fn with_source(text: &str, encoding: PositionEncoding, mut s: V) -> Reply {
    let r = &s["range"];
    let off = |k: &str| encoding.offset(text, &r[k]);
    let a = off("start").ok_or("invalid symbol start")?;
    let b = off("end").ok_or("invalid symbol end")?;
    ensure!(bounds(r).is_some(), "invalid symbol range");
    s["source"] = json!(text.get(a..b).ok_or("invalid symbol range")?);
    Ok(s)
}
fn enrich(src: &Source, rows: &[V], s: &V, depth: u64, body: bool) -> Reply {
    let mut row = match body {
        true => with_source(&src.text, src.encoding, s.clone())?,
        false => s.clone(),
    };
    row["uri"] = json!(src.uri);
    if depth > 0 {
        let mut children = vec![];
        for child in rows {
            let path = child["name_path"].as_str().unwrap();
            let parent = path.rsplit_once('/').map(|(p, _)| p);
            if parent == s["name_path"].as_str() && contains(&s["range"], &child["range"]) {
                children.push(enrich(src, rows, child, depth - 1, body)?);
            }
        }
        row["children"] = V::Array(children);
    }
    Ok(row)
}
fn kind(v: &V) -> Result<u64> {
    const KINDS: &str = "file module namespace package class method property field constructor enum interface function variable constant string number boolean array object key null enummember struct event operator typeparameter";
    if let Some(n) = v.as_u64() {
        ensure!((1..=26).contains(&n), "SymbolKind number must be 1..=26");
        return Ok(n);
    }
    let err = "kinds entries must be integer 1..=26 or symbol kind names";
    let name = v.as_str().ok_or(err)?;
    let key = name.to_ascii_lowercase().replace(['_', '-', ' '], "");
    let i = KINDS.split_whitespace().position(|k| k == key);
    Ok(i.ok_or_else(|| format!("unknown SymbolKind {name:?}"))? as u64 + 1)
}
async fn load(pool: &Pool, group: u64, uri: &str) -> Option<(Source, Vec<V>)> {
    let path = uri_path(&pool.root, uri).ok()?;
    let src = pool.source_in_group(&path, group).await.ok()?;
    let list = rows(&src.outline(pool).await.ok()?);
    Some((src, list))
}
pub async fn search(p: &Pool, src: Option<Source>, server: Option<&str>, q: &str, a: &V) -> Reply {
    let file = a["scope"] == "file";
    let workspace = a.get("scope").is_none_or(|v| v == "workspace");
    ensure!(file || workspace, "scope must be \"file\" or \"workspace\"");
    let number = |k: &str, default| a.get(k).map_or(Some(default), V::as_u64);
    let depth = number("depth", 0).unwrap_or(u64::MAX);
    let limit = number("limit", 100).unwrap_or(0);
    ensure!(depth <= 32, "depth must be 0..=32");
    ensure!((1..=500).contains(&limit), "limit must be 1..=500");
    let body = a.get("include_body").map_or(Some(false), V::as_bool);
    let body = body.ok_or("include_body must be a boolean")?;
    let raw = a.get("kinds");
    ensure!(raw.is_none_or(V::is_array), "kinds must be an array");
    let values = items(&a["kinds"]);
    let kinds = values.iter().map(kind).collect::<Result<Vec<_>>>()?;
    let kind_ok = |s: &&V| raw.is_none() || kinds.contains(&s["kind"].as_u64().unwrap_or(0));
    let (path, mut result) = (q.contains('/'), vec![]);
    if file {
        let src = src.ok_or("scope \"file\" requires path")?;
        let list = rows(&src.outline(p).await?);
        let needle = q.to_lowercase();
        let hit = |s: &&V| match path {
            true => matches(s, q),
            false => s["name"].as_str().unwrap().to_lowercase().contains(&needle),
        };
        for s in list.iter().filter(kind_ok).filter(hit).take(limit as usize) {
            result.push(enrich(&src, &list, s, depth, body)?);
        }
        return Ok(V::Array(result));
    }
    let sources = match src {
        Some(s) => vec![s],
        None => p.workspace_sources(server).await?,
    };
    let params = json!({"query":q.rsplit('/').next()});
    let (mut outcome, mut cache) = (None, HashMap::new());
    for src in sources {
        let reply = src.request(p, "workspace/symbol", params.clone()).await;
        let Ok(data) = reply else {
            outcome.get_or_insert_with(|| reply.map(drop));
            continue;
        };
        outcome = Some(Ok(()));
        let hits = items(&data).iter().filter(kind_ok);
        if !body && depth == 0 && !path {
            result.extend(hits.take(limit as usize - result.len()).cloned());
        } else {
            for hit in hits.filter(|h| h["location"]["uri"].is_string()) {
                let uri = hit["location"]["uri"].as_str().unwrap();
                let key = (src.group, uri.to_owned());
                let (source, list) = match cache.entry(key) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => match load(p, src.group, uri).await {
                        Some(data) => e.insert(data),
                        None => continue,
                    },
                };
                let r = &hit["location"]["range"];
                for s in list.iter() {
                    let same = s["name"] == hit["name"] && (!path || matches(s, q));
                    if same && (r.is_null() || contains(&s["range"], r)) {
                        result.push(enrich(source, list, s, depth, body)?);
                        if result.len() == limit as usize {
                            return Ok(V::Array(result));
                        }
                    }
                }
            }
        }
        if result.len() == limit as usize {
            break;
        }
    }
    outcome.unwrap_or(Ok(()))?;
    Ok(V::Array(result))
}
pub(crate) fn display_path(root: &Path, uri: &str) -> String {
    file_path(uri)
        .and_then(|p| {
            let rel = simplified(&p).strip_prefix(simplified(root)).ok()?;
            if rel.components().any(|c| c == Component::ParentDir) {
                return None;
            }
            crate::rel_str(rel).ok()
        })
        .unwrap_or_else(|| uri.to_owned())
}
fn display_line(range: &V) -> Result<u64> {
    range["start"]["line"]
        .as_u64()
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| "invalid reference line".into())
}
pub fn compact_incoming_calls(root: &Path, hierarchy: &V) -> Reply {
    // A prepared item identifies a target. Merging several would hide ambiguity.
    let target = match items(hierarchy) {
        [target] => target,
        [] => return Err("no call hierarchy target. Try referencing_symbols".into()),
        _ => return Err("multiple call hierarchy targets. Use full format".into()),
    };
    Ok(compact_callers(root, &target["incoming"])?.0)
}
// A repeated range is common with multiple server targets. Only distinct
// start columns on the same line count as separate positions.
pub(crate) fn compact_callers(root: &Path, incoming: &V) -> Result<(V, V)> {
    let callers = incoming
        .as_array()
        .ok_or("no incoming call data. Try referencing_symbols")?;
    let mut files = BTreeMap::<String, BTreeSet<(u64, Option<u64>)>>::new();
    for caller in callers {
        let uri = string(&caller["from"], "uri")?;
        let ranges = items(&caller["fromRanges"]);
        ensure!(!ranges.is_empty(), "missing call ranges. Use full format");
        let lines = files.entry(display_path(root, uri)).or_default();
        for range in ranges {
            lines.insert((display_line(range)?, range["start"]["character"].as_u64()));
        }
    }
    let mut calls = json!({});
    let mut multiple = json!({});
    for (file, positions) in files {
        let mut lines = Vec::new();
        let mut columns = 0;
        for (line, column) in positions {
            if lines.last() != Some(&line) {
                lines.push(line);
                columns = 0;
            }
            if column.is_some() {
                columns += 1;
                if columns > 1 {
                    multiple[&file][line.to_string()] = json!(columns);
                }
            }
        }
        calls[file] = json!(lines);
    }
    Ok((calls, multiple))
}
/// Accept both Location and LocationLink. Keep a null result distinct
/// from an explicit empty list of locations.
pub fn compact_locations(root: &Path, data: &V) -> Reply {
    let rows = match data {
        V::Null => return Ok(V::Null),
        V::Object(_) => std::slice::from_ref(data),
        V::Array(list) => list.as_slice(),
        _ => return Err("invalid locations".into()),
    };
    let mut files = BTreeMap::<String, BTreeSet<u64>>::new();
    for row in rows {
        let (uri, range) = if row.get("targetUri").is_some() {
            (string(row, "targetUri")?, &row["targetSelectionRange"])
        } else {
            (string(row, "uri")?, &row["range"])
        };
        files
            .entry(display_path(root, uri))
            .or_default()
            .insert(display_line(range)?);
    }
    Ok(serde_json::to_value(files)?)
}

pub fn compact_references(root: &Path, references: &V) -> Reply {
    let rows = references.as_array().ok_or("invalid reference list")?;
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        let loc = &row["location"];
        let uri = loc["uri"].as_str().ok_or("missing reference URI")?;
        let path = display_path(root, uri);
        let line = display_line(&loc["range"])?;
        let symbol = row["symbol"]["name_path"].as_str().unwrap_or("-");
        result.push(V::String(format!("{path}:{line} {symbol}")));
    }
    Ok(V::Array(result))
}
pub async fn enclosing(pool: &Pool, src: &Source, position: &V, locations: V) -> Reply {
    let (mut cache, mut result) = (HashMap::new(), vec![]);
    for loc in items(&locations) {
        let uri = loc["uri"].as_str().ok_or("missing reference URI")?;
        if let Entry::Vacant(e) = cache.entry(uri) {
            let outline = load(pool, src.group, uri).await;
            e.insert(outline.map(|(_, r)| r).unwrap_or_default());
        }
        let covers = |s: &&V| contains(&s["range"], &loc["range"]);
        let best = cache[uri].iter().filter(covers).reduce(|a, b| {
            let nested = contains(&a["range"], &b["range"]);
            if nested { b } else { a }
        });
        // Some servers echo the declaration despite includeDeclaration=false.
        // Only drop the exact selection under the query, never its entire line.
        if uri == src.uri
            && best.is_some_and(|s| s["selectionRange"] == loc["range"])
            && let Some((start, end)) = bounds(&loc["range"])
            && coord(position).is_some_and(|p| start <= p && p < end)
        {
            continue;
        }
        result.push(json!({"location":loc,"symbol":best}));
    }
    Ok(V::Array(result))
}
#[test]
fn distinct_call_positions() {
    let range = |column| json!({"start":{"line":8,"character":column}});
    let from = json!({"uri":"untitled:other"});
    let input = json!([
        {"from":from,"fromRanges":[range(10),range(2),range(2)]},
        {"from":from,"fromRanges":[range(10),range(17),{"start":{"line":8}},{"start":{"line":10}}]}
    ]);
    let (lines, multiple) = compact_callers(Path::new("."), &input).unwrap();
    assert_eq!(lines, json!({"untitled:other":[9,11]}));
    assert_eq!(multiple, json!({"untitled:other":{"9":3}}));
}

#[test]
fn compact_call_locations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let uri = file_uri(&root.join("src").join("a b.rs")).unwrap();
    let range = |line: u64| json!({"start":{"line":line,"character":0}});
    let calls = json!([{"incoming":[
        {"from":{"uri":uri},"fromRanges":[range(7),range(1),range(7)]},
        {"from":{"uri":uri},"fromRanges":[range(1),range(5)]},
        {"from":{"uri":"untitled:other"},"fromRanges":[range(0)]}
    ]}]);
    assert_eq!(
        compact_incoming_calls(root, &calls).unwrap(),
        json!({"src/a b.rs":[2,6,8],"untitled:other":[1]})
    );
    assert_eq!(
        compact_incoming_calls(root, &json!([{"incoming":[]}])).unwrap(),
        json!({})
    );
    for bad in [
        json!([]),
        json!([{"incoming":null}]),
        json!([{"incoming":[]},{"incoming":[]}]),
        json!([{"incoming":[{"from":{"uri":uri},"fromRanges":[]}]}]),
        json!([{"incoming":[{"from":{},"fromRanges":[range(1)]}]}]),
        json!([{"incoming":[{"from":{"uri":uri},"fromRanges":[range(u64::MAX)]}]}]),
    ] {
        assert!(compact_incoming_calls(root, &bad).is_err());
    }
}
#[test]
fn compact_reference_locations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let uri = file_uri(&root.join("src").join("a b.rs")).unwrap();
    let loc =
        |uri: &str, line: u64| json!({"uri":uri,"range":{"start":{"line":line,"character":0}}});
    let link = json!({"targetUri":uri,"targetSelectionRange":{"start":{"line":2}}});
    assert_eq!(
        compact_locations(root, &json!([loc(&uri, 12), link, loc(&uri, 12)])).unwrap(),
        json!({"src/a b.rs":[3,13]})
    );
    assert_eq!(compact_locations(root, &V::Null).unwrap(), V::Null);
    assert!(compact_locations(root, &json!([{"targetUri":uri}])).is_err());
    let row = json!({"location":loc(&uri, 12),"symbol":{"name_path":"A/f"}});
    let outside = file_uri(&root.with_file_name("other.rs")).unwrap();
    let refs = json!([row, row, {"location":loc(&outside,0),"symbol":null},
        {"location":loc("untitled:buffer",1),"symbol":null}]);
    assert_eq!(
        compact_references(root, &refs).unwrap(),
        json!([
            "src/a b.rs:13 A/f",
            "src/a b.rs:13 A/f",
            format!("{outside}:1 -"),
            "untitled:buffer:2 -"
        ])
    );
    assert_eq!(compact_references(root, &json!([])).unwrap(), json!([]));
    let invalid = json!([{"location":loc(&uri, u64::MAX)}]);
    assert!(compact_references(root, &invalid).is_err());
}
#[test]
fn paths_kinds_and_ranges() {
    let list = json!([{"name":"A","children":[{"name":"f"}]},{"name":"f"}]);
    let list = rows(&list);
    assert!(resolve_rows(&list, "f", true).is_err() && resolve_rows(&list, "/A/f", true).is_ok());
    assert_eq!(kind(&json!("Enum_Member")).unwrap(), 22);
    let r = |a, b| json!({"start":{"line":0,"character":a},"end":{"line":0,"character":b}});
    assert!(intersects(&r(0, 5), &r(5, 5)) && !intersects(&r(0, 5), &r(5, 10)));
    assert!(!intersects(&r(5, 2), &r(3, 4)));
    assert!(with_source("abc", PositionEncoding::Utf16, json!({"range":r(10,5)})).is_err());
}

#[test]
fn short_reads_preserve_exact_and_ambiguous_names() {
    let list = rows(
        &json!([{"name":"N::Box::axis"},{"name":"Rect::axis"},{"name":"(T).Get"},{"name":"Get"}]),
    );
    assert_eq!(
        resolve_rows(&list[..1], "axis", true).unwrap()["name"],
        "N::Box::axis"
    );
    assert!(resolve_rows(&list[..1], "/axis", true).is_err());
    assert!(resolve_rows(&list[..1], "axis", false).is_err());
    assert!(
        resolve_rows(&list, "axis", true)
            .unwrap_err()
            .to_string()
            .contains("Rect::axis")
    );
    assert_eq!(resolve_rows(&list, "Get", true).unwrap()["name"], "Get");
    assert_eq!(
        resolve_rows(&list[..3], "Get", true).unwrap()["name"],
        "(T).Get"
    );
}
