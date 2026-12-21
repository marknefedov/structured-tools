//! Line-oriented queries for shells and scripts.
//!
//! Results use the path:line:col:text form of grep and go to standard output.
//! Everything about the search itself goes to standard error, so a pipeline
//! only sees results. A target is a name, FILE NAME, or a position copied
//! from any tool that prints path:line or path:line:col.
use crate::{McpSession, Result, calls, lsp::*, peek::Index};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const DEF: &str = "usage: structured-tools def NAME... [--within DIR] [--no-tests]";
const REFS: &str = "usage: structured-tools refs TARGET... [--calls] [--scope] [--within DIR] [--no-tests] [--no-audit]";
const CALLERS: &str = "usage: structured-tools callers TARGET... [--depth N] [--within DIR] [--no-tests]";
const TARGETS: &str = "TARGET is a name such as Heap.Delete or parseUrl, looked up in the whole repository, or FILE NAME, or a position such as src/a.go:12:6 as printed by rg --vimgrep and by these commands. - reads targets from standard input, one per line.";
const LISTED: usize = 20;
const NODES: usize = 300;

/// One declaration or use to ask the language server about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    pub root: PathBuf,
    /// Relative to the root, with forward slashes.
    pub path: String,
    /// Zero-based line and UTF-16 column.
    pub line: usize,
    pub column: usize,
    pub label: String,
    pub declared: bool,
}

struct Hit {
    path: String,
    line: usize,
    /// Zero-based byte column in the line.
    column: usize,
    text: String,
    name: String,
    detail: bool,
}

impl Hit {
    fn show(&self, base: &Base) -> String {
        let path = base.show(&self.path);
        format!("{path}:{}:{}:{}", self.line, self.column + 1, self.text)
    }
}

/// Print paths so they work from the current directory.
struct Base {
    root: PathBuf,
    cwd: PathBuf,
}
impl Base {
    fn show(&self, rel: &str) -> String {
        let up = self.cwd.strip_prefix(&self.root).ok();
        let Some(up) = up.filter(|p| !p.as_os_str().is_empty()) else {
            return if self.cwd == self.root {
                rel.to_owned()
            } else {
                simplified(&self.root.join(rel)).display().to_string()
            };
        };
        let mut left: Vec<_> = up.components().collect();
        let mut path = Path::new(rel).components().peekable();
        while let Some(next) = path.peek()
            && left.first() == Some(next)
        {
            left.remove(0);
            path.next();
        }
        let rest: PathBuf = path.collect();
        let out: PathBuf = left.iter().map(|_| "..").collect::<PathBuf>().join(rest);
        out.to_string_lossy().replace('\\', "/")
    }
}

// Heap.Delete, Heap::Delete, Heap/Delete, (*Heap[T]).Delete and
// impl Heap<T>/Delete all name the same path.
fn segments(name: &str) -> Vec<String> {
    let mut out = vec![];
    for part in name.trim_start_matches('/').split('/') {
        let part = part.strip_prefix("impl ").unwrap_or(part);
        let part = part.rsplit(" for ").next().unwrap_or(part);
        let mut depth = 0;
        let mut flat = String::new();
        for c in part.chars() {
            depth += i32::from(matches!(c, '<' | '['));
            if depth == 0 && !matches!(c, '(' | ')' | '*' | '&') || c == '*' && flat.is_empty() {
                flat.push(c);
            }
            depth -= i32::from(matches!(c, '>' | ']') && depth > 0);
        }
        let flat = if part.starts_with("(*") {
            flat.trim_start_matches('*').to_owned()
        } else {
            flat
        };
        let flat = flat.replace("::", ".").replace('#', ".");
        out.extend(
            flat.split('.')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        );
    }
    out
}

fn glob(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, tail)) => text.strip_prefix(head).is_some_and(|rest| {
            (0..=rest.len())
                .filter(|i| rest.is_char_boundary(*i))
                .any(|i| glob(tail, &rest[i..]))
        }),
    }
}

fn matches(query: &[String], path: &str) -> bool {
    let path = segments(path);
    path.len() >= query.len()
        && path[path.len() - query.len()..]
            .iter()
            .zip(query)
            .all(|(have, want)| glob(want, have))
}

fn declarations(root: &Path, name: &str, scope: &Scope) -> Result<(Vec<Hit>, bool)> {
    let query = segments(name);
    let last = query.last().ok_or("expected a name")?;
    // A literal run of the last segment keeps most files from being parsed.
    let needle = last.split('*').max_by_key(|s| s.len()).unwrap_or_default();
    let (parts, partial) = crate::audit::search(
        root,
        needle,
        |rel| scope.accepts(rel),
        |hits: &mut Vec<Hit>, rel, text| {
            let detail = |n: &str| glob(last, n);
            let Ok(index) = Index::parse(Path::new(rel), text, &detail) else {
                return;
            };
            for (i, row) in index.names.iter().enumerate() {
                let path = row["name_path"].as_str().unwrap_or_default();
                if !matches(&query, path) {
                    continue;
                }
                let at = index.at[i];
                let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
                let line = text[start..].lines().next().unwrap_or_default();
                hits.push(Hit {
                    path: rel.to_owned(),
                    line: text[..start].matches('\n').count() + 1,
                    column: at - start,
                    text: line.to_owned(),
                    name: segments(path).join("."),
                    detail: row["detail"] == true,
                });
            }
        },
    );
    let mut hits: Vec<_> = parts.into_iter().flatten().collect();
    hits.sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
    Ok((hits, partial))
}

// Prefer what a reader would mean: real declarations over fields, code over
// test fakes, source over type stubs. Anything still ambiguous is an error.
fn choose(mut hits: Vec<Hit>) -> std::result::Result<(Hit, usize), Vec<Hit>> {
    let total = hits.len();
    let rules: [fn(&Hit) -> bool; 3] = [
        |h| !h.detail,
        |h| !calls::test_path(&h.path),
        |h| !h.path.ends_with(".d.ts") && !h.path.ends_with(".pyi"),
    ];
    for keep in rules {
        if hits.iter().any(keep) {
            hits.retain(keep);
        }
    }
    // Overloads and cfg variants repeat one path in one file.
    let same = |h: &Hit| h.path == hits[0].path && h.name == hits[0].name;
    if !hits.is_empty() && hits.iter().all(same) {
        return Ok((hits.swap_remove(0), total - 1));
    }
    Err(hits)
}

#[derive(Clone, Default)]
struct Scope {
    within: Option<String>,
    no_tests: bool,
}
impl Scope {
    fn accepts(&self, rel: &str) -> bool {
        self.within
            .as_ref()
            .is_none_or(|dir| path_starts_with(Path::new(rel), Path::new(dir)))
            && !(self.no_tests && calls::test_path(rel))
    }
    fn arguments(&self, args: &mut Value) {
        if let Some(dir) = &self.within {
            args["within"] = json!(dir);
        }
        if self.no_tests {
            args["exclude_tests"] = json!(true);
        }
    }
}

fn utf16(line: &str, byte: usize) -> usize {
    line.get(..byte).map_or(0, |s| s.encode_utf16().count())
}

fn line_of(path: &Path, line: usize) -> Result<String> {
    let text = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&text);
    let row = text.lines().nth(line);
    Ok(row
        .ok_or_else(|| format!("{} has no line {}", path.display(), line + 1))?
        .to_owned())
}

// path:line, path:line:col and either form followed by :text.
fn position(cwd: &Path, raw: &str) -> Option<(PathBuf, usize, Option<usize>)> {
    // Skip a drive letter. Try each colon, since paths can contain them.
    for (i, _) in raw.match_indices(':') {
        let rest = &raw[i + 1..];
        let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let n = digits(rest);
        if n == 0 || !matches!(rest.as_bytes().get(n), None | Some(b':')) {
            continue;
        }
        let path = cwd.join(&raw[..i]);
        if !path.is_file() {
            continue;
        }
        let line = rest[..n].parse::<usize>().ok()?.checked_sub(1)?;
        let tail = rest.get(n + 1..).unwrap_or_default();
        let m = digits(tail);
        let ends = matches!(tail.as_bytes().get(m), None | Some(b':'));
        let column = (m > 0 && ends)
            .then(|| tail[..m].parse::<usize>().ok()?.checked_sub(1))
            .flatten();
        return Some((path, line, column));
    }
    None
}

struct Finder {
    session: McpSession,
    scope: Scope,
}
impl Finder {
    fn root(&self, file: Option<&Path>) -> Result<PathBuf> {
        let raw = file.map(|f| f.to_string_lossy().into_owned());
        Ok(self.session.resolve(raw.as_deref(), None)?.0)
    }
    fn base(&self, root: &Path) -> Base {
        Base {
            root: root.to_owned(),
            cwd: self.session.cwd.clone(),
        }
    }
    fn within(&mut self, raw: &str) -> Result<()> {
        let root = self.root(None)?;
        let dir = self.session.cwd.join(raw);
        let dir = if dir.is_dir() { dir } else { root.join(raw) };
        let dir = canon(&dir, "resolving --within")?;
        ensure!(dir.is_dir(), "--within expects a directory");
        let rel = dir
            .strip_prefix(&root)
            .map_err(|_| format!("{raw} is outside {}", disp(&root)))?;
        self.scope.within = Some(crate::rel_str(rel)?).filter(|s| !s.is_empty());
        Ok(())
    }

    fn at_position(&self, raw: &str) -> Option<Result<Target>> {
        let (path, line, column) = position(&self.session.cwd, raw)?;
        Some((|| {
            let file = canon(&path, "resolving")?;
            let root = self.root(Some(&file))?;
            let rel = crate::rel_str(file.strip_prefix(&root).unwrap_or(&file))?;
            let content = line_of(&file, line)?;
            let text = std::fs::read_to_string(&file)?;
            let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
            let index = Index::parse(&file, &text, &|_| true).ok();
            let on_line = |at: &usize| (start..=start + content.len()).contains(at);
            // Without a column, take the declaration on that line.
            let known = index.as_ref().and_then(|index| {
                let i = index.at.iter().position(|at| {
                    column.map_or_else(|| on_line(at), |c| *at == start + c)
                })?;
                let name = segments(index.names[i]["name_path"].as_str()?).join(".");
                Some((index.at[i] - start, name))
            });
            let word = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
            let (column, label, declared) = match (known, column) {
                (Some((c, name)), _) => (c, name, true),
                (None, Some(c)) => {
                    let tail = content.get(c..).unwrap_or_default();
                    let end = tail.find(|c| !word(c)).unwrap_or(tail.len());
                    ensure!(end > 0, "no name at {raw}");
                    (c, tail[..end].to_owned(), false)
                }
                (None, None) => {
                    return Err(format!("no declaration on this line, add a column: {raw}").into());
                }
            };
            Ok(Target {
                root,
                path: rel,
                line,
                column: utf16(&content, column),
                label,
                declared,
            })
        })())
    }

    fn named(&self, name: &str) -> Result<Target> {
        let root = self.root(None)?;
        // Look everywhere even when results are limited to one directory.
        let (hits, partial) = declarations(&root, name, &Scope::default())?;
        if hits.is_empty() {
            let hint = if partial { " in the files searched" } else { "" };
            return Err(format!("no declaration of {name}{hint}. Try def '*{}*', FILE NAME or path:line:col for other languages", segments(name).last().map_or(name, String::as_str)).into());
        }
        let base = self.base(&root);
        match choose(hits) {
            Ok((hit, others)) => {
                if others > 0 {
                    let more = if others == 1 { "" } else { "s" };
                    eprintln!("using {} ({others} other declaration{more}, see def {name})", hit.show(&base).trim_end());
                }
                Ok(Target {
                    root,
                    column: utf16(&hit.text, hit.column),
                    path: hit.path,
                    line: hit.line - 1,
                    label: hit.name,
                    declared: true,
                })
            }
            Err(hits) => {
                let mut out = format!("{name} has {} declarations. Add the type, or pass one of these positions", hits.len());
                for hit in hits.iter().take(LISTED) {
                    out += &format!("\n{}", hit.show(&base).trim_end());
                }
                if hits.len() > LISTED {
                    out += &format!("\n{} more, see def {name}", hits.len() - LISTED);
                }
                Err(out.into())
            }
        }
    }

    // Languages without a local grammar still resolve through the server.
    fn in_file(&mut self, file: &str, name: &str) -> Result<Target> {
        let path = canon(&self.session.cwd.join(file), "resolving")?;
        let root = self.root(Some(&path))?;
        let rel = crate::rel_str(path.strip_prefix(&root).unwrap_or(&path))?;
        let bytes = std::fs::read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        let query = segments(name);
        let last = query.last().ok_or("expected a name")?;
        if let Ok(index) = Index::parse(&path, &text, &|n| n == last) {
            let mut hits = vec![];
            for (i, row) in index.names.iter().enumerate() {
                let full = row["name_path"].as_str().unwrap_or_default();
                if matches(&query, full) {
                    let at = index.at[i];
                    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
                    hits.push(Hit {
                        path: rel.clone(),
                        line: text[..start].matches('\n').count() + 1,
                        column: at - start,
                        text: text[start..].lines().next().unwrap_or_default().to_owned(),
                        name: segments(full).join("."),
                        detail: row["detail"] == true,
                    });
                }
            }
            if !hits.is_empty() {
                let base = self.base(&root);
                let (hit, _) = choose(hits).map_err(|hits| {
                    let rows: Vec<_> = hits.iter().map(|h| h.show(&base)).collect();
                    format!("{name} is ambiguous in {file}\n{}", rows.join("\n"))
                })?;
                return Ok(Target {
                    root,
                    path: rel,
                    line: hit.line - 1,
                    column: utf16(&hit.text, hit.column),
                    label: hit.name,
                    declared: true,
                });
            }
        }
        let params = json!({"name":"symbols","arguments":{"path":disp(&path).to_string()}});
        let (outline, _) = calls::query_session(&mut self.session, &params)?;
        let row = crate::symbols::resolve_rows(&crate::symbols::rows(&outline), name, true)?;
        let start = crate::symbols::selection(&row)?;
        let (line, column) = crate::symbols::coord(&start).ok_or("missing symbol position")?;
        Ok(Target {
            root,
            path: rel,
            line: line as usize,
            column: column as usize,
            label: name.to_owned(),
            declared: true,
        })
    }

    pub fn find(&mut self, raw: &str) -> Result<Target> {
        match self.at_position(raw) {
            Some(found) => found,
            None => self.named(raw),
        }
    }

    // FILE NAME... keeps the older form. Every other word stands alone.
    fn targets(&mut self, words: &[String]) -> Vec<(String, Result<Target>)> {
        let file = |w: &String| self.session.cwd.join(w).is_file();
        if let [first, names @ ..] = words
            && !names.is_empty()
            && file(first)
            && !names.iter().any(file)
        {
            let first = first.clone();
            return names
                .iter()
                .map(|n| (n.clone(), self.in_file(&first, n)))
                .collect();
        }
        let mut out = vec![];
        for word in words {
            if word == "-" {
                for line in io::stdin().lock().lines().map_while(io::Result::ok) {
                    // Accept rows that carry a label or a scope in other columns.
                    let cells = line.split('\t').map(str::trim);
                    let cell = cells
                        .clone()
                        .find(|c| position(&self.session.cwd, c).is_some())
                        .or_else(|| cells.clone().find(|c| !c.is_empty()));
                    if let Some(cell) = cell {
                        out.push((cell.to_owned(), self.find(cell)));
                    }
                }
            } else {
                out.push((word.clone(), self.find(word)));
            }
        }
        // rg can print several matches of one declaration.
        let mut seen = HashSet::new();
        out.retain(|(_, t)| t.as_ref().map_or(true, |t| seen.insert(t.clone())));
        out
    }

    fn uses(&mut self, target: &Target, audit: bool, scope: bool) -> Result<Value> {
        let mut args = json!({"root":disp(&target.root).to_string(),"path":target.path,
            "line":target.line,"character":target.column,"format":"lines",
            "audit":audit,"_declared":target.declared,"_scope":scope});
        self.scope.arguments(&mut args);
        let params = json!({"name":"references","arguments":args});
        let (mut data, review) = calls::query_session(&mut self.session, &params)?;
        if let Some(n) = review.as_ref().and_then(|r| r["excluded"].as_object()?.values().next()) {
            data["excluded"] = n.clone();
        }
        Ok(data)
    }
}

/// Resolve a rename target without repeating the lookup rules.
pub fn locate(raw: &str) -> Result<Target> {
    let mut finder = Finder {
        session: McpSession::cli()?,
        scope: Scope::default(),
    };
    finder.find(raw)
}

struct Args {
    words: Vec<String>,
    finder: Finder,
    calls: bool,
    scope: bool,
    audit: bool,
    depth: usize,
}

fn parse(args: &[OsString], usage: &str, allowed: &[&str]) -> Result<Args> {
    let mut out = Args {
        words: vec![],
        finder: Finder {
            session: McpSession::cli()?,
            scope: Scope::default(),
        },
        calls: false,
        scope: false,
        audit: true,
        depth: 1,
    };
    let mut args = args
        .iter()
        .map(|a| a.to_str().ok_or("expected UTF-8 argument"));
    let mut within = None;
    while let Some(arg) = args.next() {
        let arg = arg?;
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        let flag = match flag {
            "--exclude-tests" => "--no-tests",
            "-d" => "--depth",
            "-c" => "--calls",
            "-s" => "--scope",
            other => other,
        };
        if !flag.starts_with('-') || flag == "-" {
            out.words.push(arg.to_owned());
            continue;
        }
        ensure!(allowed.contains(&flag), "unknown option {arg}\n{usage}");
        let mut value = || -> Result<String> {
            Ok(match inline {
                Some(value) => value.to_owned(),
                None => args.next().ok_or(usage)??.to_owned(),
            })
        };
        match flag {
            "--within" => within = Some(value()?),
            "--depth" => out.depth = value()?.parse::<usize>()?.clamp(1, 8),
            "--no-tests" => out.finder.scope.no_tests = true,
            "--calls" => out.calls = true,
            "--scope" => out.scope = true,
            _ => out.audit = false,
        }
    }
    ensure!(!out.words.is_empty(), "{usage}");
    if let Some(dir) = within {
        out.finder.within(&dir)?;
    }
    Ok(out)
}

fn help(args: &[OsString], usage: &str, text: &str) -> bool {
    let asked = args.iter().any(|a| a == "-h" || a == "--help");
    if asked {
        println!("{usage}\n{text}");
    }
    asked
}

// A closed pipe is how head and grep -q say they have enough.
fn emit(out: &mut impl Write, line: &str) -> Result<bool> {
    match writeln!(out, "{line}") {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn def(args: &[OsString]) -> Result<()> {
    if help(
        args,
        DEF,
        "Find declarations by name in Go, Python, Rust, JS and TS files, without a language server. Prints path:line:col:text. NAME can be qualified (Heap.Delete) and use * (Heap.*, parse*). Pipe the result into refs - or callers -, or print bodies with read NAME.",
    ) {
        return Ok(());
    }
    let args = parse(args, DEF, &["--within", "--no-tests"])?;
    let root = args.finder.root(None)?;
    let base = args.finder.base(&root);
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut missing = vec![];
    for name in &args.words {
        let (hits, partial) = declarations(&root, name, &args.finder.scope)?;
        if partial {
            eprintln!("{name}: some files were not searched");
        }
        if hits.is_empty() {
            missing.push(name.as_str());
        }
        for hit in hits {
            if !emit(&mut out, &hit.show(&base))? {
                return Ok(());
            }
        }
    }
    out.flush().or_else(quiet)?;
    ensure!(missing.is_empty(), "no declaration of {}", missing.join(", "));
    Ok(())
}

fn quiet(e: io::Error) -> io::Result<()> {
    if e.kind() == io::ErrorKind::BrokenPipe {
        Ok(())
    } else {
        Err(e)
    }
}

/// Print bodies for read when its arguments are names instead of a file.
pub fn bodies(names: &[&str]) -> Result<()> {
    let mut finder = Finder {
        session: McpSession::cli()?,
        scope: Scope::default(),
    };
    let mut out = io::stdout().lock();
    let mut failed = vec![];
    for name in names {
        let show = |t: Target| -> Result<String> {
            let file = t.root.join(&t.path);
            let text = std::fs::read_to_string(&file)?;
            let index = Index::parse(&file, &text, &|_| true)?;
            let start: usize = text.split_inclusive('\n').take(t.line).map(str::len).sum();
            let i = index
                .at
                .iter()
                .position(|at| {
                    let line = text[start..].lines().next().unwrap_or_default();
                    *at >= start && utf16(line, at - start) == t.column && *at <= start + line.len()
                })
                .ok_or("declaration moved, retry")?;
            let (first, last) = index.lines[i];
            let path = finder_base(&t).show(&t.path);
            Ok(format!("{path}:{first}-{last} {}\n{}", t.label, index.body(i, &text)))
        };
        match finder.find(name).and_then(show) {
            Ok(text) => writeln!(out, "{text}")?,
            Err(e) => failed.push(e.to_string()),
        }
    }
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}

fn finder_base(target: &Target) -> Base {
    Base {
        root: target.root.clone(),
        cwd: std::env::current_dir()
            .and_then(|d| d.canonicalize())
            .unwrap_or_default(),
    }
}

fn plural(n: u64, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// One line that says what was found and whether anything is left to check.
pub fn describe(audit: &Value, name: &str, show: impl Fn(&str) -> String) -> Vec<String> {
    let Some(rows) = audit["unaccounted"].as_array() else {
        return vec![];
    };
    let n = |key: &str| audit[key].as_u64().unwrap_or(0);
    let mut parts = vec![];
    for (key, word) in [
        ("other_symbols", "other symbol"),
        ("comments", "comment"),
        ("strings", "string"),
        ("other_projects", "separate project"),
        ("unverified", "not checked"),
    ] {
        if n(key) > 0 {
            parts.push(match key {
                "unverified" => format!("{} not checked", n(key)),
                "other_projects" => format!("{} in separate projects", n(key)),
                _ => plural(n(key), word),
            });
        }
    }
    let gaps = rows.len() as u64 + n("unaccounted_more");
    let rest = if parts.is_empty() {
        format!("no other matches of \"{name}\"")
    } else {
        format!("other matches of \"{name}\": {}", parts.join(", "))
    };
    let mut out = vec![if gaps == 0 && audit["partial"] != true {
        format!("{rest}. Nothing unaccounted for")
    } else {
        format!("{rest}. {gaps} to check by hand")
    }];
    for row in rows.iter().filter_map(Value::as_str) {
        let (path, tail) = row.split_once(':').unwrap_or((row, ""));
        out.push(format!("  ? {}:{tail}", show(path)));
    }
    if n("unaccounted_more") > 0 {
        out.push(format!("  ? {} more", n("unaccounted_more")));
    }
    if audit["partial"] == true {
        out.push("  some files were too large or not reached in time".into());
    }
    out
}

/// Older formats keep their JSON output.
pub fn structured(args: &[OsString]) -> bool {
    args.iter().any(|a| {
        a.to_str().is_some_and(|a| {
            matches!(
                a,
                "--json" | "--usage" | "--source" | "--usage-source" | "--coverage" | "--root" | "--audit"
            )
        })
    })
}

pub fn refs(args: &[OsString]) -> Result<()> {
    if help(
        args,
        REFS,
        &format!("Print every use of a symbol as path:line:col:text, resolved by the project's language server, so other symbols with the same name are left out.\n{TARGETS}\n--calls   only direct calls.\n--scope   print path:line:col, the enclosing function and the text, separated by tabs.\n--within  only uses in this directory. --no-tests skips test files.\nStandard error reports the totals and accounts for every other match of the same word: other symbols, comments, strings, and a list of any the server could not see, with the reason (build tags, cfg, macros, untyped receivers). When nothing is unaccounted for, a text search would add nothing.\nSeveral targets prefix each line with the name and a tab.\nJSON: --json, --usage, --source or --usage-source with FILE NAME."),
    ) {
        return Ok(());
    }
    let mut args = parse(
        args,
        REFS,
        &["--calls", "--scope", "--within", "--no-tests", "--no-audit"],
    )?;
    let targets = args.finder.targets(&args.words.clone());
    let many = targets.len() > 1;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed = 0;
    for (raw, target) in targets {
        let found = target.and_then(|t| {
            let data = args.finder.uses(&t, args.audit, args.scope)?;
            Ok((t, data))
        });
        let (target, data) = match found {
            Ok(found) => found,
            Err(e) => {
                out.flush().or_else(quiet)?;
                eprintln!("{raw}: {e}");
                failed += 1;
                continue;
            }
        };
        let base = args.finder.base(&target.root);
        let rows = crate::tools::items(&data["rows"]);
        let (mut shown, mut files) = (0, HashSet::new());
        for row in rows {
            if args.calls && row[3] != true {
                continue;
            }
            let path = row[0].as_str().unwrap_or_default();
            shown += 1;
            files.insert(path);
            let at = format!("{}:{}:{}", base.show(path), row[1], row[2]);
            let text = row[4].as_str().unwrap_or_default();
            let line = if args.scope {
                format!("{at}\t{}\t{}", row[5][0].as_str().unwrap_or("-"), text.trim())
            } else {
                format!("{at}:{text}")
            };
            let line = if many {
                format!("{}\t{line}", target.label)
            } else {
                line
            };
            if !emit(&mut out, &line)? {
                return Ok(());
            }
        }
        out.flush().or_else(quiet)?;
        let calls = rows.iter().filter(|r| r[3] == true).count();
        let what = if args.calls { "call" } else { "use" };
        let mut head = format!(
            "{} at {}:{}: {} in {}",
            target.label,
            base.show(&target.path),
            target.line + 1,
            plural(shown, what),
            plural(files.len() as u64, "file")
        );
        if !args.calls && calls > 0 && calls != rows.len() {
            head += &format!(" ({})", plural(calls as u64, "call"));
        }
        if let Some(n) = data["excluded"].as_u64() {
            head += &format!(". {} outside the requested scope", plural(n, "use"));
        }
        eprintln!("{head}");
        let name = target.label.rsplit('.').next().unwrap_or_default();
        for line in describe(&data["audit"], name, |p| base.show(p)) {
            eprintln!("{line}");
        }
    }
    ensure!(failed == 0, "{failed} of the lookups failed");
    Ok(())
}

pub fn callers(args: &[OsString]) -> Result<()> {
    if help(
        args,
        CALLERS,
        &format!("Print the functions that use a symbol, then their callers, down to --depth N levels (default 1). Each line is path:line:col, a tab, and the enclosing function, indented by level. A use that is not a direct call, such as passing a function as a value, is marked with (value).\n{TARGETS}"),
    ) {
        return Ok(());
    }
    let mut args = parse(args, CALLERS, &["--depth", "--within", "--no-tests"])?;
    let targets = args.finder.targets(&args.words.clone());
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed = 0;
    let mut nodes = 0;
    for (raw, target) in targets {
        let target = match target {
            Ok(target) => target,
            Err(e) => {
                eprintln!("{raw}: {e}");
                failed += 1;
                continue;
            }
        };
        let base = args.finder.base(&target.root);
        let head = format!("{}:{}\t{}", base.show(&target.path), target.line + 1, target.label);
        if !emit(&mut out, &head)? {
            return Ok(());
        }
        let mut seen = HashSet::from([(target.path.clone(), target.line)]);
        // Depth first keeps each caller below the function it calls.
        let mut stack = vec![(target, 1)];
        let mut pending: Vec<(usize, String, Option<Target>)> = vec![];
        while let Some((node, depth)) = stack.pop() {
            let data = args.finder.uses(&node, false, true)?;
            let mut found = HashSet::new();
            for row in crate::tools::items(&data["rows"]).iter().rev() {
                let Some(scope) = row[5][0].as_str() else {
                    continue;
                };
                let path = row[0].as_str().unwrap_or_default().to_owned();
                let line = row[5][1].as_u64().unwrap_or_default() as usize;
                if !found.insert((path.clone(), line)) {
                    continue;
                }
                let label = segments(scope).join(".");
                let mark = if row[3] == true { "" } else { " (value)" };
                let repeat = !seen.insert((path.clone(), line));
                let again = if repeat && depth < args.depth { " (above)" } else { "" };
                let text = format!(
                    "{}{}:{}:{}\t{label}{mark}{again}",
                    "  ".repeat(depth),
                    base.show(&path),
                    row[1],
                    row[2]
                );
                let next = (!repeat && depth < args.depth).then(|| Target {
                    root: node.root.clone(),
                    path,
                    line,
                    column: row[5][2].as_u64().unwrap_or_default() as usize,
                    label,
                    declared: true,
                });
                pending.push((depth, text, next));
            }
            // Print until the next node that still needs its own callers.
            while let Some((depth, text, next)) = pending.pop() {
                nodes += 1;
                if nodes > NODES {
                    out.flush().or_else(quiet)?;
                    return Err(format!("stopped after {NODES} callers, lower --depth or add --within").into());
                }
                if !emit(&mut out, &text)? {
                    return Ok(());
                }
                if let Some(next) = next {
                    stack.push((next, depth + 1));
                    break;
                }
            }
        }
    }
    out.flush().or_else(quiet)?;
    ensure!(failed == 0, "{failed} of the lookups failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_share_one_path() {
        for name in [
            "Heap.Delete",
            "Heap::Delete",
            "Heap/Delete",
            "Heap#Delete",
            "(*Heap[T]).Delete",
            "/(Heap).Delete",
            "impl<T> Drop for Heap<Vec<T>>/Delete",
            "&Heap<'a>/Delete",
        ] {
            assert_eq!(segments(name), ["Heap", "Delete"], "{name}");
        }
        assert!(matches(&segments("Delete"), "pkg/(*Heap[T]).Delete"));
        assert!(matches(&segments("He*.*"), "(*Heap[T]).Delete"));
        assert!(!matches(&segments("Queue.Delete"), "(*Heap[T]).Delete"));
        assert!(!matches(&segments("a.b.c"), "b/c"));
    }

    #[test]
    fn positions_from_other_tools() {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = cwd.join("src/query.rs");
        for (raw, want) in [
            ("src/query.rs:3", Some((2, None))),
            ("src/query.rs:3:7", Some((2, Some(6)))),
            ("src/query.rs:3:7:fn x(a: 1)", Some((2, Some(6)))),
            ("src/query.rs:3:fn x()", Some((2, None))),
            ("src/query.rs:0", None),
            ("src/missing.rs:3", None),
            ("Type::method", None),
            ("src/query.rs", None),
        ] {
            let want = want.map(|(line, col)| (file.clone(), line, col));
            assert_eq!(position(cwd, raw), want, "{raw}");
        }
    }

    #[test]
    fn paths_follow_the_current_directory() {
        let base = |cwd: &str| Base {
            root: "/r".into(),
            cwd: cwd.into(),
        };
        assert_eq!(base("/r").show("a/b.go"), "a/b.go");
        assert_eq!(base("/r/a").show("a/b.go"), "b.go");
        assert_eq!(base("/r/a/c").show("a/b.go"), "../b.go");
        assert_eq!(base("/r/d").show("a/b.go"), "../a/b.go");
    }

    #[test]
    fn prefer_code_over_fakes_and_fields() {
        let hit = |path: &str, name: &str, detail| Hit {
            path: path.into(),
            line: 1,
            column: 0,
            text: String::new(),
            name: name.into(),
            detail,
        };
        let list = vec![
            hit("a_test.go", "T.Run", false),
            hit("a.go", "T.Run", false),
            hit("b.go", "O.Run", true),
        ];
        let (one, others) = choose(list).ok().unwrap();
        assert_eq!((one.path.as_str(), others), ("a.go", 2));
        let overloads = vec![hit("a.ts", "f", false), hit("a.ts", "f", false)];
        assert!(choose(overloads).is_ok());
        let two = vec![hit("a.go", "A.Run", false), hit("b.go", "B.Run", false)];
        assert_eq!(choose(two).err().unwrap().len(), 2);
    }

    #[test]
    fn summaries_say_when_to_stop() {
        let audit = json!({"matches":9,"references":2,"other_symbols":1,"comments":3,"unaccounted":[]});
        assert_eq!(
            describe(&audit, "Run", str::to_owned),
            ["other matches of \"Run\": 1 other symbol, 3 comments. Nothing unaccounted for"]
        );
        let audit = json!({"unaccounted":["a.go:3 [//go:build x] Run()"],"unaccounted_more":2});
        assert_eq!(
            describe(&audit, "Run", |p| format!("../{p}")),
            [
                "no other matches of \"Run\". 3 to check by hand",
                "  ? ../a.go:3 [//go:build x] Run()",
                "  ? 2 more"
            ]
        );
        assert!(describe(&Value::Null, "Run", str::to_owned).is_empty());
    }
}
