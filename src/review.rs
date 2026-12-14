//! Bounded text checks. Matches can flag omissions or veto deletion, never add edits.
use crate::{calls::Options, edits::Plan, lsp::*, tools::Source};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 128 << 20;
const MAX_LINES: usize = 24;

fn word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

pub fn identifier(src: &Source, position: &Value) -> Option<String> {
    let i = src.encoding.offset(&src.text, position)?;
    let (left, right) = src.text.split_at(i);
    let start = left.trim_end_matches(word).len();
    let end = src.text.len() - right.trim_start_matches(word).len();
    (start < end).then(|| src.text[start..end].to_owned())
}

pub fn edits(root: &Path, plan: &Plan, name: &str) -> Option<Value> {
    let Some(path) = file_path(&plan.source.uri) else {
        return Some(json!({"partial":true,"reason":"Cannot determine source file"}));
    };
    // Include uncovered mentions even in edited files, using the validated
    // post-edit buffer. No need to wait for an editor to save or reindex.
    let overlay = plan
        .changes
        .iter()
        .map(|c| (c.path.as_path(), c.after.as_str()))
        .collect();
    scan(root, &path, name, overlay, None)
}

pub fn calls(
    root: &Path,
    path: &Path,
    item: &Value,
    lines: &Value,
    options: &Options,
) -> Option<Value> {
    if path.extension()? != "rs" {
        return None;
    }
    let name = item["name"].as_str().unwrap_or_default();
    scan(root, path, name, HashMap::new(), Some((lines, options)))
}

type Hits = BTreeMap<String, Vec<usize>>;
#[derive(Default)]
struct Report {
    possible_cfg: Hits,
    remaining: Hits,
    partial: bool,
    truncated: bool,
}
impl Report {
    fn finish(self) -> Option<Value> {
        let mut v = json!({});
        if !self.possible_cfg.is_empty() {
            v["possible_cfg"] = json!(self.possible_cfg);
        }
        if !self.remaining.is_empty() {
            v["remaining"] = json!(self.remaining);
        }
        if self.partial {
            v["partial"] = json!(true);
        }
        if self.truncated {
            v["truncated"] = json!(true);
        }
        (!v.as_object()?.is_empty()).then_some(v)
    }
}

// Read only ordinary files below the project root. Bound both individual
// reads and the total work even if entries change during traversal.
fn read(root: &Path, path: &Path, budget: &mut u64) -> Option<String> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() || m.len() > MAX_SOURCE_BYTES || m.len() > *budget {
        return None;
    }
    let file = project_file(root, path).ok()?;
    let mut text = String::new();
    *budget -= m.len();
    let size = fs::File::open(file)
        .ok()?
        .take(m.len() + 1)
        .read_to_string(&mut text)
        .ok()?;
    (size as u64 == m.len()).then_some(text)
}

// Check the conventional Rust module declarations as well as local
// attributes. This is a hint, not an evaluation of Cargo's feature graph.
fn gated_module(root: &Path, path: &Path, budget: &mut u64) -> bool {
    let mut child = path.to_owned();
    if path.ends_with("mod.rs") {
        child.pop();
    }
    while let Some(dir) = child.parent().filter(|p| p.starts_with(root)) {
        let Some(stem) = child.file_stem().and_then(|s| s.to_str()) else {
            break;
        };
        let declaration = format!("mod {stem};");
        let files = ["lib.rs", "main.rs", "mod.rs"].map(|s| dir.join(s));
        let sibling = (dir != root).then(|| dir.with_extension("rs"));
        for parent in files.into_iter().chain(sibling) {
            if parent == path {
                continue;
            }
            if let Some(text) = read(root, &parent, budget)
                && text
                    .match_indices(&declaration)
                    .any(|(i, _)| near_cfg(&text[..i]))
            {
                return true;
            }
        }
        child.pop();
    }
    false
}

fn near_cfg(before: &str) -> bool {
    // Do not attribute a previous item's cfg to the next statement.
    for line in before.lines().rev().take(16) {
        let s = line.trim();
        if s.starts_with("#[cfg(") && s.contains("feature") {
            return true;
        }
        if !(s.is_empty()
            || s.starts_with("//")
            || s.starts_with("#[")
            || s == "pub"
            || s.starts_with("pub(") && s.ends_with(')'))
        {
            break;
        }
    }
    false
}

fn related(ext: &str, path: &Path) -> bool {
    let Some(other) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if other == ext {
        return true;
    }
    let family: &[&str] = match ext {
        "c" | "h" | "hpp" | "hh" | "hxx" | "cc" | "cpp" | "cxx" | "ipp" | "inl" => &[
            "c", "h", "hpp", "hh", "hxx", "cc", "cpp", "cxx", "ipp", "inl",
        ],
        "js" | "jsx" | "ts" | "tsx" | "mts" | "cts" | "mjs" | "cjs" => {
            &["js", "jsx", "ts", "tsx", "mts", "cts", "mjs", "cjs"]
        }
        "py" | "pyi" => &["py", "pyi"],
        _ => return false,
    };
    family.contains(&other)
}

fn candidate(line: &str, name: &str, calls: bool) -> bool {
    line.match_indices(name).any(|(i, _)| {
        let (left, right) = (&line[..i], &line[i + name.len()..]);
        if left.ends_with(word) || right.starts_with(word) {
            return false;
        }
        if !calls {
            return true;
        }
        let tail = right.trim_start();
        !line.trim_start().starts_with("//")
            && !left.trim_end().ends_with("fn")
            && (tail.starts_with('(') || tail.starts_with("::<"))
    })
}

fn scan(
    root: &Path,
    path: &Path,
    name: &str,
    overlay: HashMap<&Path, &str>,
    calls: Option<(&Value, &Options)>,
) -> Option<Value> {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.is_empty() || name.is_empty() || !name.chars().all(word) {
        return Some(json!({"partial":true,"reason":"Cannot check this identifier or file type"}));
    }
    let rust = ext == "rs";
    let mut report = Report::default();
    let mut count = 0;
    (report.partial, report.truncated) = walk(
        root,
        path,
        ext,
        overlay,
        calls.map(|(_, o)| o),
        |p, rel, text, budget| {
            if !text.contains(name) {
                return true;
            }
            let mut gate = None;
            let mut offset = 0;
            for (i, line) in text.split_inclusive('\n').enumerate() {
                let before = &text[..offset];
                offset += line.len();
                let n = i + 1;
                if !candidate(line, name, calls.is_some()) {
                    continue;
                }
                if let Some(lines) = calls.and_then(|(m, _)| m[rel].as_array())
                    && lines
                        .binary_search_by_key(&(n as u64), |v| v.as_u64().unwrap_or_default())
                        .is_ok()
                {
                    continue;
                }
                let cfg = rust
                    && (near_cfg(before)
                        || (line.trim_start().starts_with("#[cfg(") && line.contains("feature"))
                        || *gate.get_or_insert_with(|| gated_module(root, p, budget)));
                if calls.is_some() && !cfg {
                    continue;
                }
                if count >= MAX_LINES {
                    return false;
                }
                let hits = if cfg {
                    &mut report.possible_cfg
                } else {
                    &mut report.remaining
                };
                hits.entry(rel.to_owned()).or_default().push(n);
                count += 1;
            }
            true
        },
    );
    report.finish()
}

// Share a single directory walk, byte budget and time limit across all targets.
// The callback can stop the scan early when its output limit is reached.
fn walk(
    root: &Path,
    path: &Path,
    ext: &str,
    overlay: HashMap<&Path, &str>,
    options: Option<&Options>,
    mut visit: impl FnMut(&Path, &str, &str, &mut u64) -> bool,
) -> (bool, bool) {
    let mut dirs = vec![
        options
            .and_then(|o| o.within.as_ref())
            .map_or_else(|| root.to_owned(), |p| root.join(p)),
    ];
    let mut partial = false;
    let source = root.join(path);
    let (mut entries, mut budget) = (0, MAX_BYTES);
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Some(dir) = dirs.pop() {
        let Ok(list) = fs::read_dir(dir) else {
            partial = true;
            continue;
        };
        let first = dirs.len();
        for entry in list {
            entries += 1;
            if entries > MAX_ENTRIES || budget == 0 || Instant::now() >= deadline {
                return (true, false);
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                partial = true;
                continue;
            };
            let p = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.')
                    && !matches!(
                        &*name,
                        "target" | "node_modules" | "vendor" | "build" | "dist"
                    )
                {
                    dirs.push(p);
                }
                continue;
            }
            if !kind.is_file() || !related(ext, &p) {
                continue;
            }
            let Some(rel) = p
                .strip_prefix(root)
                .ok()
                .and_then(|path| crate::rel_str(path).ok())
            else {
                partial = true;
                continue;
            };
            if options.is_some_and(|o| !o.accepts(&rel)) {
                continue;
            }
            let disk;
            let text = if let Some(text) = overlay.get(p.as_path()) {
                *text
            } else {
                let Some(data) = read(root, &p, &mut budget) else {
                    partial = true;
                    continue;
                };
                disk = data;
                &disk
            };
            if !visit(&p, &rel, text, &mut budget) {
                return (partial, true);
            }
        }
        // Visit the source subtree before large sibling trees such as
        // generated compiler fixtures, even when the time budget runs out.
        if let Some(i) = dirs[first..].iter().position(|p| source.starts_with(p)) {
            let last = dirs.len() - 1;
            dirs.swap(first + i, last);
        }
    }
    (partial, false)
}

// Text is only a cross-check. It cannot resolve overloads, imports or build
// configurations. Keep it separate from the language server's counts.
fn looks_like_call(line: &str, name: &str) -> bool {
    if ["#", "//", "*"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    {
        return false;
    }
    line.match_indices(name).any(|(i, _)| {
        let (left, right) = (&line[..i], &line[i + name.len()..]);
        if left.ends_with(word) || right.starts_with(word) {
            return false;
        }
        let previous = left.split_whitespace().next_back();
        if matches!(previous, Some("def" | "function" | "func" | "fn" | "class")) {
            return false;
        }
        let rest = right.trim_start();
        rest.starts_with('(')
            || rest.starts_with("::<")
            || rest.starts_with('<') && rest.contains(">(")
    })
}

// Common one-line imports such as "from pkg import foo as bar".
// An alias may also refer to a different module, so only flag candidates.
fn aliases<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let mut names = vec![];
    if !text.contains(" as ") {
        return names;
    }
    for line in text.lines().map(str::trim_start) {
        if !line.starts_with("from ") && !line.starts_with("import ") && !line.starts_with("use ") {
            continue;
        }
        for (i, _) in line.match_indices(name) {
            if line[..i].ends_with(word) {
                continue;
            }
            if let Some(after) = line[i + name.len()..].strip_prefix(" as ") {
                let alias = after.split(|c| !word(c)).next().unwrap_or_default();
                if !alias.is_empty() && !names.contains(&alias) {
                    names.push(alias);
                    if names.len() == 8 {
                        return names;
                    }
                }
            }
        }
    }
    names
}

pub fn batch(
    root: &Path,
    path: &Path,
    rows: &serde_json::Map<String, Value>,
    options: &Options,
) -> Option<Value> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mut targets = vec![];
    let mut info = json!({});
    for (key, row) in rows {
        if let Some(calls) = row.get("calls") {
            let name = key.rsplit('/').next().unwrap_or_default();
            let name = name.strip_prefix("r#").unwrap_or(name);
            if ext.is_empty() || name.is_empty() || !name.chars().all(word) {
                info["partial"] = json!(true);
                continue;
            }
            targets.push((key, name, calls));
        }
    }
    let mut count = 0;
    if !targets.is_empty() {
        let mut scanned = 0;
        let (partial, truncated) = walk(
            root,
            path,
            ext,
            HashMap::new(),
            Some(options),
            |_, rel, text, _| {
                scanned += 1;
                for &(key, name, calls) in &targets {
                    let lines = crate::tools::items(&calls[rel]);
                    if lines.is_empty() && !text.contains(name) {
                        continue;
                    }
                    let aliases = aliases(text, name);
                    for (i, line) in text.lines().enumerate() {
                        let n = (i + 1) as u64;
                        let reported = lines
                            .binary_search_by_key(&n, |v| v.as_u64().unwrap_or_default())
                            .is_ok();
                        let line = line.trim();
                        let found = looks_like_call(line, name)
                            || aliases.iter().any(|a| looks_like_call(line, a));
                        if found == reported {
                            continue;
                        }
                        if count >= MAX_LINES {
                            return false;
                        }
                        let kind = if reported { "check" } else { "possible" };
                        let entries = &mut info[kind][key];
                        if entries.is_null() {
                            *entries = json!([]);
                        }
                        let snippet: String = line.chars().take(140).collect();
                        entries
                            .as_array_mut()
                            .unwrap()
                            .push(json!(format!("{rel}:{n} {snippet}")));
                        count += 1;
                    }
                }
                true
            },
        );
        info["files_scanned"] = json!(scanned);
        if partial {
            info["partial"] = json!(true);
        }
        if truncated {
            info["truncated"] = json!(true);
        }
    }
    (!info.as_object()?.is_empty()).then_some(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn check_calls_and_aliases() {
        let source = "from a import escape as quote\nuse a::escape as encode;\n";
        assert_eq!(aliases(source, "escape"), vec!["quote", "encode"]);
        assert!(looks_like_call("return foo::<u8>();", "foo"));
        assert!(looks_like_call("foo<T>(arg)", "foo"));
        for line in [
            "// foo()",
            "func foo()",
            "def foo():",
            "register(foo)",
            "notfoo()",
            "foo_bar()",
        ] {
            assert!(!looks_like_call(line, "foo"), "{line}");
        }
    }

    #[test]
    fn identifiers_and_gates() {
        let src = Source {
            text: std::sync::Arc::new("🦀 café_2()".to_owned()),
            ..Source::default()
        };
        let at = |n| identifier(&src, &json!({"line":0,"character":n}));
        assert_eq!(at(4).as_deref(), Some("café_2"));
        assert_eq!(at(1), None);
        assert!(candidate("f();", "f", true));
        assert!(!candidate("fn f() {}", "f", true));
        assert!(!candidate("xfoo fooé foo_bar", "foo", false));
        assert!(near_cfg("#[cfg(feature = \"opt\")]\n/// A module\npub "));
        assert!(!near_cfg("#[cfg(feature = \"opt\")]\nmod previous;\n"));
        assert!(related("hpp", Path::new("app.cpp")));
        assert!(related("ts", Path::new("App.tsx")));
        assert!(!related("go", Path::new("app.go.bak")));
    }
}
