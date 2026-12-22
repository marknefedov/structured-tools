//! def, read, refs and callers. Results go to standard output in the form
//! path:line:col:text. Everything about the search goes to standard error, so
//! a pipeline only sees results.
use crate::daemon::Client;
use crate::index::{Index, body};
use crate::lsp::{Encoding, items, location, position, relative};
use crate::scan::{Answer, Audit, Known, audit};
use crate::target::{Base, HELP, Scope, Target, declarations, find, targets};
use crate::{Options, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const NODES: usize = 400;
const PROBES: usize = 20_000;
const PROBE_TIME: Duration = Duration::from_secs(30);

pub struct Use {
    pub path: String,
    /// One-based line.
    pub line: usize,
    pub column: usize,
    pub call: bool,
    pub text: String,
    /// The enclosing declaration and where it is named.
    pub scope: Option<Target>,
}

pub struct Uses {
    pub rows: Vec<Use>,
    pub excluded: usize,
    pub audit: Option<Audit>,
}

// Direct calls, including f<T>(x), f::<T>(x), f[T](x), f?.(x) and f!(x).
fn is_call(tail: &str) -> bool {
    let word = |c: char| matches!(c, '_' | '$' | '#') || c.is_alphanumeric();
    let mut rest = tail.trim_start_matches(word);
    if rest.len() == tail.len() {
        return false;
    }
    if rest.starts_with("::<") {
        rest = &rest[2..];
    }
    if let Some(open) = rest.chars().next().filter(|c| matches!(c, '<' | '[')) {
        let close = if open == '<' { '>' } else { ']' };
        let mut depth = 0;
        let end = rest.char_indices().find_map(|(i, c)| {
            let arrow = rest[..i].ends_with(['-', '=']);
            depth += i32::from(c == open) - i32::from(c == close && !arrow);
            (depth == 0).then_some(i + 1)
        });
        rest = &rest[end.unwrap_or(rest.len())..];
    }
    let rest = rest
        .strip_prefix("?.")
        .or(rest.strip_prefix('!'))
        .unwrap_or(rest);
    rest.trim_start().starts_with('(')
}

pub struct Session {
    pub base: Base,
    pub client: Client,
}

impl Session {
    pub fn new() -> Result<Self> {
        let base = Base::find()?;
        let client = Client::new(&base.root);
        Ok(Self { base, client })
    }

    /// Exact byte positions by path from the root.
    fn positions(&self, rows: &[Value], encoding: Encoding) -> (Known, HashMap<String, String>) {
        let mut files = BTreeMap::<PathBuf, BTreeSet<(usize, usize)>>::new();
        for row in rows {
            if let Some((path, range)) = location(row)
                && let Some(start) = position(&range["start"])
            {
                files.entry(path).or_default().insert(start);
            }
        }
        let (mut known, mut texts) = (Known::new(), HashMap::new());
        for (path, starts) in files {
            let path = path
                .canonicalize()
                .map_or(path, |p| crate::lsp::plain(&p).to_owned());
            let rel =
                relative(&self.base.root, &path).unwrap_or_else(|| path.display().to_string());
            let text = self.base.read(&rel).unwrap_or_default();
            let lines: Vec<_> = text.lines().collect();
            let byte = |(line, column): (usize, usize)| {
                let row = lines.get(line).copied().unwrap_or_default();
                (line, encoding.byte(row, column).unwrap_or(0))
            };
            let spots: Vec<_> = starts.into_iter().map(byte).collect();
            known.entry(rel.clone()).or_default().extend(spots);
            texts.insert(rel, text);
        }
        (known, texts)
    }

    pub fn uses(
        &mut self,
        target: &Target,
        scope: &Scope,
        check: bool,
        scopes: bool,
    ) -> Result<Uses> {
        let file = self.base.root.join(&target.path);
        let at = Some((target.line, target.column));
        let extra = json!({"context":{"includeDeclaration":false}});
        let (data, encoding) = self
            .client
            .ask(&file, at, "textDocument/references", extra)?;
        let (mut known, texts) = self.positions(items(&data), encoding);
        let own = (target.line, target.column);
        if target.declared
            && let Some(starts) = known.get_mut(&target.path)
        {
            // Some servers list the declaration even when asked not to.
            starts.remove(&own);
        }
        let mut out = Uses {
            rows: vec![],
            excluded: 0,
            audit: None,
        };
        let sorted: BTreeMap<_, BTreeSet<_>> = known
            .iter()
            .map(|(p, s)| (p, s.iter().copied().collect()))
            .collect();
        for (path, starts) in sorted {
            if !scope.accepts(path) {
                out.excluded += starts.len();
                continue;
            }
            let text = &texts[path];
            let index = scopes
                .then(|| Index::new(Path::new(path), text, |_| false))
                .flatten();
            let mut lines = text.split_inclusive('\n');
            let (mut n, mut offset, mut row) = (0, 0, lines.next().unwrap_or_default());
            for (line, column) in starts {
                while n < line {
                    offset += row.len();
                    row = lines.next().unwrap_or_default();
                    n += 1;
                }
                let around = index.as_ref().and_then(|i| i.around(offset + column));
                out.rows.push(Use {
                    path: path.clone(),
                    line: line + 1,
                    column,
                    call: row.get(column..).is_some_and(is_call),
                    text: row.trim_end().to_owned(),
                    scope: around.map(|d| {
                        let (line, _, column) = crate::index::place(text, d.at);
                        Target {
                            path: path.clone(),
                            line: line - 1,
                            column,
                            label: d.label(),
                            declared: true,
                        }
                    }),
                });
            }
        }
        if check {
            known.entry(target.path.clone()).or_default().insert(own);
            out.audit = self.audit(target, &known, |rel| scope.accepts(rel))?;
        }
        Ok(out)
    }

    /// Account for the other matches, asking the server where text cannot tell.
    pub fn audit(
        &mut self,
        target: &Target,
        known: &Known,
        accepts: impl Fn(&str) -> bool + Sync,
    ) -> Result<Option<Audit>> {
        let Some(mut found) = audit(
            &self.base.root,
            &target.path,
            &target.label,
            target.declared.then_some(target.line),
            known,
            accepts,
        ) else {
            return Ok(None);
        };
        let mut parts = target.label.rsplit('.');
        if let (Some(name), Some(class)) = (parts.next(), parts.next()) {
            found.discard(|owner| {
                let label = format!("{owner}.{name}");
                owner != class
                    && declarations(&self.base, &label, &Scope::default())
                        .is_ok_and(|(hits, _)| !hits.is_empty())
            });
        }
        let sites: Vec<_> = found
            .sites
            .iter()
            .filter(|s| s.probe)
            .take(PROBES)
            .collect();
        if sites.is_empty() {
            return Ok(Some(found));
        }
        let sites: Vec<_> = sites
            .iter()
            .map(|s| (self.base.root.join(&s.path), s.line - 1, s.column))
            .collect();
        let home = self.base.root.join(&target.path);
        let answers = self.client.definitions(&sites, PROBE_TIME)?;
        let answers = answers.into_iter().map(|rows| {
            let rows = rows?;
            Some(if rows.is_empty() {
                Answer::Nothing
            } else if rows
                .iter()
                .any(|(path, line)| *path == home && *line == target.line)
            {
                Answer::Same
            } else {
                Answer::Other
            })
        });
        found.settle(answers.collect());
        Ok(Some(found))
    }
}

// A closed pipe is how head and grep -q say they have enough.
pub fn emit(out: &mut impl Write, line: &str) -> Result<bool> {
    match writeln!(out, "{line}") {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn finish(out: &mut impl Write) -> Result<()> {
    match out.flush() {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub const DEF: &str = "st def NAME... [--within DIR] [--no-tests]";
pub fn def(args: &[String]) -> Result<()> {
    let text = "Find declarations by name in Go, Python, Rust, JS and TS files, from syntax alone. Prints path:line:col:text. NAME can be qualified (Heap.Delete) and use * (Heap.*, parse*). Pipe the result into st refs - or st callers -, or print whole declarations with st read NAME.";
    let Some(options) = Options::parse(args, DEF, text, &["--within", "--no-tests"])? else {
        return Ok(());
    };
    let base = Base::find()?;
    let scope = options.scope(&base)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let mut missing = vec![];
    for name in &options.words {
        let (hits, partial) = declarations(&base, name, &scope)?;
        if partial {
            eprintln!("{name}: some files were not searched");
        }
        if hits.is_empty() {
            missing.push(name.as_str());
        }
        for hit in &hits {
            if !emit(&mut out, &base.row(hit))? {
                return Ok(());
            }
        }
    }
    finish(&mut out)?;
    ensure!(
        missing.is_empty(),
        "no declaration of {}",
        missing.join(", ")
    );
    Ok(())
}

pub const READ: &str = "st read NAME... | FILE [NAME...]";
pub fn read(args: &[String]) -> Result<()> {
    let text = "Print whole declarations by name, wherever they are in the repository, each under a path:first-last line. With only a FILE, list what it declares. NAME can be qualified (Heap.Delete), use * (Heap.*) or be a position (a.go:12).";
    let Some(options) = Options::parse(args, READ, text, &["--within", "--no-tests"])? else {
        return Ok(());
    };
    let base = Base::find()?;
    let mut out = BufWriter::new(io::stdout().lock());
    if let [word] = options.words.as_slice()
        && let Some(file) = base.file(word)
    {
        let text = base.read(&file)?;
        let index = Index::new(Path::new(&file), &text, |_| false)
            .ok_or("no grammar for this language, read the file directly")?;
        for d in &index.decls {
            let row = format!("{}-{}\t{}", d.lines.0, d.lines.1, d.label());
            if !emit(&mut out, &row)? {
                return Ok(());
            }
        }
        return finish(&mut out);
    }
    let mut failed = vec![];
    let mut show = |target: &Target| -> Result<bool> {
        let text = base.read(&target.path)?;
        let index = Index::new(Path::new(&target.path), &text, |_| true);
        let start: usize = text
            .split_inclusive('\n')
            .take(target.line)
            .map(str::len)
            .sum();
        let at = start + target.column;
        let index = index.ok_or("no grammar for this language")?;
        let own = index
            .decls
            .iter()
            .find(|d| d.at == at)
            .or_else(|| index.around(at));
        let d = own.ok_or("no declaration here")?;
        let head = format!(
            "{}:{}-{} {}",
            base.show(&target.path),
            d.lines.0,
            d.lines.1,
            d.label()
        );
        emit(&mut out, &format!("{head}\n{}", body(d, &text)))
    };
    let (file, names) = match options.words.as_slice() {
        [first, rest @ ..] if base.file(first).is_some() => (base.file(first), rest),
        all => (None, all),
    };
    for name in names {
        let found: Result<Vec<Target>> = if file.is_none() && !name.contains('*') {
            find(&base, name).map(|t| vec![t])
        } else {
            let scope = options.scope(&base)?;
            declarations(&base, name, &scope).and_then(|(hits, _)| {
                let mut hits = hits;
                hits.retain(|h| file.as_ref().is_none_or(|f| *f == h.path));
                ensure!(!hits.is_empty(), "no declaration of {name}");
                Ok(hits
                    .iter()
                    .map(|h| Target {
                        path: h.path.clone(),
                        line: h.line - 1,
                        column: h.column,
                        label: h.decl.label(),
                        declared: true,
                    })
                    .collect())
            })
        };
        match found {
            Ok(list) => {
                for target in &list {
                    if !show(target)? {
                        return Ok(());
                    }
                }
            }
            Err(e) => failed.push(e.to_string()),
        }
    }
    finish(&mut out)?;
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}

pub const REFS: &str = "st refs TARGET... [--calls] [--scope] [--within DIR] [--no-tests]";
pub fn refs(args: &[String]) -> Result<()> {
    let text = format!(
        "Print every use of a symbol as path:line:col:text. The project's language server resolves them, so other symbols with the same name are left out.\n{HELP}\n--calls   only direct calls\n--scope   print path:line:col, the enclosing function and the text, separated by tabs\n--within  only uses in this directory\n--no-tests  skip test files\n-l        print each path:line once, without columns or text\nStandard error reports the totals and accounts for every other match of the word, listing any the server could not see with the reason (build tags, cfg, macros, untyped receivers). When it says nothing is left to check, a text search would add nothing.\nSeveral targets prefix each line with the name and a tab."
    );
    let flags = ["--calls", "--scope", "--within", "--no-tests", "--lines"];
    let Some(options) = Options::parse(args, REFS, &text, &flags)? else {
        return Ok(());
    };
    let mut s = Session::new()?;
    let scope = options.scope(&s.base)?;
    let list = targets(&s.base, &mut s.client, &options.words);
    let many = list.len() > 1;
    let mut out = BufWriter::new(io::stdout().lock());
    let mut failed = 0;
    for (raw, target) in list {
        let found = target.and_then(|t| Ok((s.uses(&t, &scope, true, options.scope)?, t)));
        let (found, target) = match found {
            Ok(found) => found,
            Err(e) => {
                finish(&mut out)?;
                eprintln!("{raw}: {e}");
                failed += 1;
                continue;
            }
        };
        let (mut shown, mut files) = (0, HashSet::new());
        let mut last = None;
        for row in found.rows.iter().filter(|r| r.call || !options.calls) {
            shown += 1;
            files.insert(&row.path);
            let at = format!("{}:{}:{}", s.base.show(&row.path), row.line, row.column + 1);
            if options.lines && last.replace((&row.path, row.line)) == Some((&row.path, row.line)) {
                continue;
            }
            // Generated code can put a whole program on one line.
            let text: String = row.text.chars().take(400).collect();
            let mut line = if options.lines {
                format!("{}:{}", s.base.show(&row.path), row.line)
            } else if options.scope {
                let scope = row.scope.as_ref().map_or("-", |t| &t.label);
                format!("{at}\t{scope}\t{}", text.trim())
            } else {
                format!("{at}:{text}")
            };
            if many {
                line = format!("{}\t{line}", target.label);
            }
            if !emit(&mut out, &line)? {
                return Ok(());
            }
        }
        finish(&mut out)?;
        let what = if options.calls { "call" } else { "use" };
        let place = format!("{}:{}", s.base.show(&target.path), target.line + 1);
        let mut head = format!(
            "{} at {place}: {} in {}",
            target.label,
            plural(shown, what),
            plural(files.len(), "file")
        );
        let calls = found.rows.iter().filter(|r| r.call).count();
        if !options.calls && calls > 0 && calls < found.rows.len() {
            head += &format!(" ({})", plural(calls, "call"));
        } else if options.calls && calls < found.rows.len() {
            head += &format!(", and {}", plural(found.rows.len() - calls, "other use"));
        }
        if found.excluded > 0 {
            head += &format!(". {} outside this scope", plural(found.excluded, "use"));
        }
        eprintln!("{head}");
        if let Some(audit) = found.audit {
            for line in audit.report(target.name(), |p| s.base.show(p)) {
                eprintln!("{line}");
            }
        }
    }
    ensure!(failed == 0, "{} failed", plural(failed, "lookup"));
    Ok(())
}

pub const CALLERS: &str = "st callers TARGET... [--depth N] [--within DIR] [--no-tests]";
pub fn callers(args: &[String]) -> Result<()> {
    let text = format!(
        "Print the functions that use a symbol, then their callers, down to --depth levels (default 1). Each line is path:line:col, a tab and the function, indented by level. (value) marks a use that is not a direct call, such as passing the function along.\n{HELP}"
    );
    let flags = ["--depth", "--within", "--no-tests"];
    let Some(options) = Options::parse(args, CALLERS, &text, &flags)? else {
        return Ok(());
    };
    let mut s = Session::new()?;
    let scope = options.scope(&s.base)?;
    let list = targets(&s.base, &mut s.client, &options.words);
    let mut out = BufWriter::new(io::stdout().lock());
    let (mut failed, mut nodes) = (0, 0);
    for (raw, target) in list {
        let target = match target {
            Ok(target) => target,
            Err(e) => {
                eprintln!("{raw}: {e}");
                failed += 1;
                continue;
            }
        };
        let head = format!(
            "{}:{}\t{}",
            s.base.show(&target.path),
            target.line + 1,
            target.label
        );
        if !emit(&mut out, &head)? {
            return Ok(());
        }
        let key = |t: &Target| (t.path.clone(), t.line);
        let mut seen = HashSet::from([key(&target)]);
        // Rows still to print, last first, with the function to follow after each.
        let mut stack = vec![(0, String::new(), Some(target))];
        while let Some((depth, text, next)) = stack.pop() {
            if depth > 0 {
                nodes += 1;
                if nodes > NODES {
                    finish(&mut out)?;
                    return Err(format!(
                        "stopped after {NODES} callers, lower --depth or add --within"
                    )
                    .into());
                }
                if !emit(&mut out, &text)? {
                    return Ok(());
                }
            }
            let Some(node) = next else { continue };
            let found = s.uses(&node, &scope, false, true)?;
            let mut once = HashSet::new();
            let mut rows = vec![];
            for row in found.rows {
                let Some(caller) = row.scope else { continue };
                if !once.insert(key(&caller)) {
                    continue;
                }
                let fresh = seen.insert(key(&caller));
                let deeper = depth + 1 < options.depth;
                let text = format!(
                    "{}{}:{}:{}\t{}{}{}",
                    "  ".repeat(depth + 1),
                    s.base.show(&row.path),
                    row.line,
                    row.column + 1,
                    caller.label,
                    if row.call { "" } else { " (value)" },
                    if deeper && !fresh { " (see above)" } else { "" }
                );
                rows.push((depth + 1, text, (fresh && deeper).then_some(caller)));
            }
            stack.extend(rows.into_iter().rev());
        }
    }
    finish(&mut out)?;
    ensure!(failed == 0, "{} failed", plural(failed, "lookup"));
    Ok(())
}

#[test]
fn call_syntax_by_language() {
    for tail in [
        "f(a)",
        "f (a)",
        "f<T>(a)",
        "f::<Vec<u8>>()",
        "f[int](a)",
        "f?.(a)",
        "f!(a)",
        "#f()",
    ] {
        assert!(is_call(tail), "{tail}");
    }
    for tail in [
        "f, g()",
        "f)",
        "f<T> = (",
        "f::g()",
        "(f)()",
        "f: (a) => b",
        "f::<Fn() -> T>;",
    ] {
        assert!(!is_call(tail), "{tail}");
    }
}
