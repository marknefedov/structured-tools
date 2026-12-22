//! A declaration together with what a reader looks up next: who uses it, which
//! tests cover it, and the signatures of what it calls. Everything here goes
//! by name, so it needs no language server and answers at once.
use crate::index::{Decl, Index, Lang, parse, place};
use crate::query::{emit, finish};
use crate::scan::search;
use crate::target::{Base, Hit, Scope, declarations, find, is_test, may_declare};
use crate::{Options, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use tree_sitter::Node;

const USAGE: &str = "st show NAME|FILE|path:line... [-s] [--within DIR]";
const TEXT: &str = "Print whole declarations with line numbers, then by name where each is used, the tests that mention it, and the signatures of what it calls. NAME can be qualified (Heap.Delete) or use * (Heap.*). With a FILE, list what it declares.\n-s  only the source";
/// Longer functions are shown in part.
const BODY: usize = 260;
const PART: usize = 200;
const USES: usize = 12;
const TESTS: usize = 6;
const CALLS: usize = 14;
/// Declarations printed in full for one name.
const SHOWN: usize = 3;
const TIME: Duration = Duration::from_millis(1500);

fn short(text: &str, limit: usize) -> String {
    let text = text.trim();
    let mut out: String = text.chars().take(limit).collect();
    if out.len() < text.len() {
        out += "…";
    }
    out
}

/// The declaration up to its body, on one line.
fn signature(text: &str, d: &Decl) -> String {
    let head = &text[d.span.start..d.head.max(d.at)];
    let head = head.split_whitespace().collect::<Vec<_>>().join(" ");
    short(head.trim_end_matches(['{', '=', ' ']), 170)
}

fn outline(out: &mut impl Write, base: &Base, file: &str) -> Result<bool> {
    let text = base.read(file)?;
    let index = Index::new(Path::new(file), &text, |_| false)
        .ok_or("no grammar for this language, read the file directly")?;
    for d in &index.decls {
        let pad = "  ".repeat(d.path.len().saturating_sub(1).min(6));
        let row = format!("{}-{}\t{pad}{}", d.lines.0, d.lines.1, signature(&text, d));
        if !emit(out, &row)? {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Subject {
    path: String,
    text: String,
    index: Index,
    /// Position in the index.
    own: usize,
}

impl Subject {
    fn new(base: &Base, path: &str, line: usize, column: usize) -> Result<Self> {
        let text = base.read(path)?;
        let index =
            Index::new(Path::new(path), &text, |_| true).ok_or("no grammar for this language")?;
        let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
        let at = start + column;
        let around = index.around(at).map(|d| d.at);
        let own = index
            .decls
            .iter()
            .position(|d| d.at == at)
            .or_else(|| index.decls.iter().position(|d| Some(d.at) == around))
            .ok_or("no declaration here")?;
        Ok(Self {
            path: path.to_owned(),
            text,
            index,
            own,
        })
    }

    fn decl(&self) -> &Decl {
        &self.index.decls[self.own]
    }

    fn source(&self, out: &mut impl Write, base: &Base) -> Result<bool> {
        let d = self.decl();
        let path = base.show(&self.path);
        let (first, last) = d.lines;
        let mut stop = last;
        let inside: Vec<_> = self
            .index
            .decls
            .iter()
            .filter(|o| !o.detail && o.at != d.at && d.span.contains(&o.at))
            .collect();
        let long = last + 1 - first > BODY;
        if long {
            // A long scope full of functions is better read as a list of them.
            stop = if inside.len() > 5 {
                first + 15
            } else {
                first + PART - 1
            };
        }
        emit(out, &format!("{path}:{first}-{last} {}", d.label()))?;
        let lines = self.text.lines().enumerate().skip(first - 1);
        for (i, line) in lines.take(stop + 1 - first) {
            if !emit(out, &format!("{}\t{line}", i + 1))? {
                return Ok(false);
            }
        }
        if long {
            emit(
                out,
                &format!("… {} more lines, to {path}:{last}", last - stop),
            )?;
            if inside.len() > 5 {
                emit(out, "it declares:")?;
                for o in inside.iter().take(80) {
                    let row = format!("{}-{}\t{}", o.lines.0, o.lines.1, signature(&self.text, o));
                    emit(out, &row)?;
                }
            }
        }
        Ok(true)
    }

    /// Only the enclosing function can use what it declares inside.
    fn local(&self) -> bool {
        let d = self.decl();
        // A service often returns its functions as { name, other }.
        let mut returned = self.text.match_indices(d.name()).filter(|(i, _)| {
            let before = self.text[..*i].trim_end();
            let after = self.text[i + d.name().len()..].trim_start();
            before.ends_with(['{', ',']) && after.starts_with(['}', ','])
        });
        returned.next().is_none()
            && self.index.decls.iter().any(|o| {
                let head = self.text[o.span.start..o.at].split_whitespace();
                !o.detail
                    && o.at != d.at
                    && o.span.contains(&d.at)
                    && !head.into_iter().any(crate::check::holds_members)
            })
    }
}

struct Use {
    path: String,
    line: usize,
    label: String,
    text: String,
    test: bool,
}

fn quoted(mut node: Node<'_>) -> bool {
    loop {
        let kind = node.kind();
        if kind.contains("comment") || kind.contains("string") {
            return !kind.starts_with("interpolat");
        }
        if matches!(kind, "template_substitution" | "interpolation") {
            return false;
        }
        match node.parent() {
            Some(parent) => node = parent,
            None => return false,
        }
    }
}

fn imports(mut node: Node<'_>) -> bool {
    loop {
        if matches!(
            node.kind(),
            "use_declaration"
                | "import_statement"
                | "import_from_statement"
                | "import_declaration"
                | "export_clause"
        ) {
            return true;
        }
        match node.parent() {
            Some(parent) => node = parent,
            None => return false,
        }
    }
}

/// Where the name appears in code, likely places first, and in how many more
/// files it appears.
fn uses(base: &Base, subjects: &[Subject], scope: &Scope) -> (Vec<Use>, usize) {
    let subject = &subjects[0];
    let d = subject.decl();
    let name = d.name().trim_start_matches(['#', '@']).to_owned();
    let owners: HashSet<&str> = subjects
        .iter()
        .filter_map(|s| s.decl().path.iter().rev().nth(1))
        .map(String::as_str)
        .collect();
    let lang = Lang::of(Path::new(&subject.path));
    let member = matches!(lang, Some(Lang::Go | Lang::Rust))
        && owners.iter().any(|o| o.starts_with(char::is_uppercase));
    let homes: HashSet<&str> = subjects.iter().map(|s| s.path.as_str()).collect();
    let local = subjects.iter().all(Subject::local);
    let began = Instant::now();
    let word = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    let accepts = |rel: &str| {
        Lang::of(Path::new(rel)) == lang && scope.accepts(rel) && (!local || homes.contains(rel))
    };
    let whole = |text: &str, i: usize| {
        !text[..i].ends_with(word)
            && !text[i + name.len()..].starts_with(word)
            && (!member || text[..i].ends_with(['.', ':']))
    };
    let (parts, _) = search(
        &base.root,
        &name,
        accepts,
        |hits: &mut Vec<(String, bool)>, rel, text| {
            if text.match_indices(&name).any(|(i, _)| whole(text, i)) {
                hits.push((rel.to_owned(), owners.iter().any(|o| text.contains(o))));
            }
        },
    );
    let mut files: Vec<_> = parts.into_iter().flatten().collect();
    let near = |path: &str| {
        let pairs = path.split('/').zip(subject.path.split('/'));
        std::cmp::Reverse(pairs.take_while(|(a, b)| a == b).count())
    };
    files.sort_by_cached_key(|(path, known)| {
        (
            !homes.contains(path.as_str()),
            !known,
            near(path),
            path.clone(),
        )
    });
    let mut out: Vec<Use> = vec![];
    let mut left = 0;
    for (n, (path, _)) in files.iter().enumerate() {
        let tests = out.iter().filter(|u| u.test).count();
        if tests >= 4 * TESTS && out.len() - tests >= 4 * USES || n > 0 && began.elapsed() > TIME {
            left = files.len() - n;
            break;
        }
        let file = Path::new(path);
        let Ok(text) = base.read(path) else { continue };
        let (Some(tree), Some(index)) = (parse(file, &text), Index::new(file, &text, |_| true))
        else {
            continue;
        };
        for (i, _) in text.match_indices(&name) {
            if !whole(&text, i) || index.decls.iter().any(|d| d.at == i || d.at + 1 == i) {
                continue;
            }
            let leaf = tree
                .root_node()
                .descendant_for_byte_range(i, i + name.len());
            // { name } only passes it on.
            let Some(leaf) = leaf.filter(|l| l.kind() != "shorthand_property_identifier") else {
                continue;
            };
            if quoted(leaf) || imports(leaf) {
                continue;
            }
            let (line, row, _) = place(&text, i);
            if out
                .last()
                .is_some_and(|u| u.path == *path && u.line == line)
            {
                continue;
            }
            let label = index.around(i).map(Decl::label).unwrap_or_default();
            let inside = |part: &str| matches!(part, "test" | "tests") || part.ends_with("_tests");
            out.push(Use {
                path: path.clone(),
                line,
                test: is_test(path) || label.split('.').any(inside),
                label,
                text: short(row, 110),
            });
        }
    }
    (out, left)
}

fn callee<'t>(node: Node<'t>, text: &'t str) -> Option<(&'t str, &'t str)> {
    if !matches!(node.kind(), "call_expression" | "call") {
        return None;
    }
    let mut f = node.child_by_field_name("function")?;
    if f.kind() == "generic_function" {
        f = f.child_by_field_name("function")?;
    }
    let part = |field: &str| f.child_by_field_name(field).map(|n| &text[n.byte_range()]);
    match f.kind() {
        "identifier" => Some(("", &text[f.byte_range()])),
        "scoped_identifier" => Some((part("path").unwrap_or_default(), part("name")?)),
        "field_expression" => Some((".", part("field")?)),
        "selector_expression" => Some((".", part("field")?)),
        "member_expression" => Some((".", part("property")?)),
        "attribute" => Some((".", part("attribute")?)),
        _ => None,
    }
}

const BUILT_IN: &[&str] = &[
    "len",
    "min",
    "max",
    "sum",
    "all",
    "any",
    "print",
    "format",
    "open",
    "map",
    "filter",
    "zip",
    "sorted",
    "range",
    "append",
    "copy",
    "delete",
    "panic",
    "Some",
    "Err",
    "Box",
    "Vec",
    "Error",
    "String",
    "Number",
    "super",
    "require",
    "assert",
    "isinstance",
    "getattr",
    "str",
];

// Methods that nearly always belong to a standard library.
const COMMON: &[&str] = &[
    "new",
    "default",
    "empty",
    "with_capacity",
    "from",
    "into",
    "clone",
    "copy",
    "map",
    "filter",
    "get",
    "get_mut",
    "set",
    "has",
    "add",
    "insert",
    "remove",
    "delete",
    "push",
    "pop",
    "len",
    "size",
    "iter",
    "iter_mut",
    "into_iter",
    "next",
    "collect",
    "contains",
    "contains_key",
    "find",
    "index",
    "join",
    "split",
    "replace",
    "trim",
    "format",
    "print",
    "println",
    "write",
    "read",
    "open",
    "close",
    "take",
    "skip",
    "zip",
    "fold",
    "reduce",
    "sum",
    "min",
    "max",
    "all",
    "any",
    "some",
    "every",
    "sort",
    "extend",
    "append",
    "clear",
    "entry",
    "or_default",
    "unwrap",
    "expect",
    "ok",
    "err",
    "then",
    "catch",
    "is_some",
    "is_none",
    "is_empty",
    "as_ref",
    "as_mut",
    "as_str",
    "to_string",
    "to_owned",
    "toString",
    "keys",
    "values",
    "items",
    "make",
    "of",
    "pipe",
    "succeed",
    "fail",
    "gen",
    "fn",
    "log",
    "error",
    "Error",
    "String",
    "Number",
    "Some",
    "Ok",
    "Err",
    "Box",
    "Vec",
    "super",
    "require",
    "assert",
    "assertEqual",
    "call",
    "apply",
    "retain",
    "resize",
    "position",
    "chars",
    "bytes",
    "lines",
    "parse",
    "slice",
    "concat",
    "includes",
    "startsWith",
    "endsWith",
    "forEach",
    "flatMap",
    "start",
    "end",
    "run",
    "id",
];

/// Declarations of what the body calls, when the name leaves little doubt.
fn calls(base: &Base, subject: &Subject) -> Vec<(String, usize, String)> {
    let d = subject.decl();
    let file = Path::new(&subject.path);
    let Some(tree) = parse(file, &subject.text) else {
        return vec![];
    };
    let mut wanted: Vec<(String, String)> = vec![];
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.end_byte() <= d.head || node.start_byte() >= d.span.end {
            continue;
        }
        if node.start_byte() >= d.head
            && let Some((from, name)) = callee(node, &subject.text)
            && name != d.name()
            && name.len() > 2
            && !(if from.is_empty() { BUILT_IN } else { COMMON }).contains(&name)
            && !wanted.iter().any(|(_, n)| n == name)
        {
            wanted.push((from.to_owned(), name.to_owned()));
        }
        let mut children: Vec<_> = node.named_children(&mut node.walk()).collect();
        children.reverse();
        stack.extend(children);
    }
    type Found = (String, usize, String, Vec<String>);
    let mut found: HashMap<String, Vec<Found>> = HashMap::new();
    let add = |found: &mut HashMap<String, Vec<Found>>, path: &str, text: &str, d: &Decl| {
        let row = (
            path.to_owned(),
            d.lines.0,
            signature(text, d),
            d.path.clone(),
        );
        found.entry(d.name().to_owned()).or_default().push(row);
    };
    for o in subject.index.decls.iter().filter(|o| !o.detail) {
        if !d.span.contains(&o.at) && wanted.iter().any(|(_, n)| n == o.name()) {
            add(&mut found, &subject.path, &subject.text, o);
        }
    }
    let lang = Lang::of(file);
    // A plain call to a function in the same file needs no search.
    let near = |(from, name): &&(String, String)| from != "." && found.contains_key(name);
    let rest = wanted.iter().filter(|w| !near(w));
    let rest: HashSet<&str> = rest.map(|(_, n)| n.as_str()).collect();
    let look = |hits: &mut Vec<Found>, rel: &str, text: &str| {
        let declares = |name: &&str| text.contains(*name) && may_declare(text, name, name);
        if !rest.iter().any(declares) {
            return;
        }
        let Some(index) = Index::new(Path::new(rel), text, |_| false) else {
            return;
        };
        for d in index.decls.iter().filter(|d| rest.contains(d.name())) {
            let row = (
                rel.to_owned(),
                d.lines.0,
                signature(text, d),
                d.path.clone(),
            );
            hits.push(row);
        }
    };
    let accepts =
        |rel: &str| rel != subject.path && Lang::of(Path::new(rel)) == lang && !is_test(rel);
    let mut parts = vec![];
    if !rest.is_empty() {
        parts = search(&base.root, "", accepts, look).0;
    }
    for row in parts.into_iter().flatten() {
        let name = row.3.last().cloned().unwrap_or_default();
        found.entry(name).or_default().push(row);
    }
    let package = |path: &str| {
        path.split('/')
            .take(2)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut out = vec![];
    for (from, name) in &wanted {
        let Some(rows) = found.get(name) else {
            continue;
        };
        let kind = from.rsplit("::").next().unwrap_or_default();
        let owner = d.path.iter().rev().nth(1);
        let tries: [&dyn Fn(&Found) -> bool; 4] = [
            &|f| kind == "Self" && f.3.iter().rev().nth(1) == owner,
            &|f| kind.len() > 1 && f.3.iter().rev().nth(1).is_some_and(|o| o == kind),
            &|f| from != "." && f.0 == subject.path,
            &|f| from != "." && package(&f.0) == package(&subject.path),
        ];
        let some = |test: &dyn Fn(&Found) -> bool| {
            let hits: Vec<_> = rows.iter().filter(|f| test(f)).collect();
            (hits.len() == 1).then(|| hits[0])
        };
        let one = tries
            .iter()
            .find_map(|t| some(t))
            .or_else(|| some(&|_| true));
        if let Some((path, line, text, _)) = one {
            out.push((path.clone(), *line, text.clone()));
        }
    }
    out
}

fn context(out: &mut impl Write, base: &Base, subjects: &[Subject], scope: &Scope) -> Result<bool> {
    let (rows, left) = uses(base, subjects, scope);
    let (tests, code): (Vec<_>, Vec<_>) = rows.iter().partition(|u| u.test);
    for (list, what, limit) in [(code, "used", USES), (tests, "tests", TESTS)] {
        if list.is_empty() {
            continue;
        }
        let more = match (list.len() > limit, left) {
            (false, 0) => String::new(),
            (true, 0) => format!(", first {limit}"),
            (_, n) => format!(", and {n} more files not searched"),
        };
        emit(out, &format!("{what} {}{more}:", list.len()))?;
        // A file is named once.
        let mut groups = BTreeMap::<usize, Vec<&&Use>>::new();
        let mut order: Vec<&str> = vec![];
        for u in list.iter().take(limit) {
            let i = order.iter().position(|p| *p == u.path).unwrap_or_else(|| {
                order.push(&u.path);
                order.len() - 1
            });
            groups.entry(i).or_default().push(u);
        }
        for (i, list) in groups {
            emit(out, &format!("  {}", base.show(order[i])))?;
            for u in list {
                let row = format!("    {} in {}: {}", u.line, u.label, u.text);
                if !emit(out, &row.replace(" in :", ":"))? {
                    return Ok(false);
                }
            }
        }
    }
    let mut list: Vec<_> = subjects.iter().flat_map(|s| calls(base, s)).collect();
    let mut seen = HashSet::new();
    list.retain(|(path, line, _)| seen.insert((path.clone(), *line)));
    if !list.is_empty() {
        emit(out, "calls:")?;
        for (path, line, text) in list.iter().take(CALLS) {
            emit(out, &format!("  {}:{line} {text}", base.show(path)))?;
        }
        if list.len() > CALLS {
            emit(out, &format!("  {} more", list.len() - CALLS))?;
        }
    }
    Ok(true)
}

pub fn cli(args: &[String]) -> Result<()> {
    let flags = ["--source", "--within", "--no-tests"];
    let Some(options) = Options::parse(args, USAGE, TEXT, &flags)? else {
        return Ok(());
    };
    let base = Base::find()?;
    let scope = options.scope(&base)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let (mut failed, mut within) = (vec![], None);
    for (i, word) in options.words.iter().enumerate() {
        if let Some(file) = base.file(word) {
            // FILE NAME... looks the names up in that file.
            let names = options.words.get(i + 1);
            if names.is_none_or(|next| base.file(next).is_some()) {
                outline(&mut out, &base, &file)?;
            }
            within = Some(file);
            continue;
        }
        let mut also = vec![];
        let hits: Result<Vec<_>> = if word.contains(':') && !word.contains("::") {
            find(&base, word).map(|t| vec![(t.path, t.line, t.column)])
        } else {
            declarations(&base, word, &scope).and_then(|(mut hits, _)| {
                hits.retain(|h| within.as_ref().is_none_or(|f| *f == h.path));
                ensure!(
                    !hits.is_empty(),
                    "no declaration of {word}. Try st def '*{}*'",
                    word.rsplit(['.', ':']).next().unwrap_or(word)
                );
                // Bodies before signatures, code before tests and stubs.
                hits.sort_by_cached_key(|h| {
                    let bare = h.decl.head >= h.decl.span.end;
                    let stub = h.path.ends_with(".d.ts") || h.path.ends_with(".pyi");
                    (
                        h.decl.detail,
                        bare,
                        is_test(&h.path),
                        stub,
                        h.path.clone(),
                        h.line,
                    )
                });
                // The best kind in full, and the rest in a line each.
                let kind = |h: &Hit| {
                    (
                        h.decl.detail,
                        h.decl.head >= h.decl.span.end,
                        is_test(&h.path),
                    )
                };
                let best = kind(&hits[0]);
                let same = hits
                    .iter()
                    .take(SHOWN)
                    .take_while(|h| kind(h) == best)
                    .count();
                also.extend(hits.drain(same..).map(|h| base.row(&h)));
                let place = |h: Hit| (h.path, h.line - 1, h.column);
                Ok(hits.into_iter().map(place).collect())
            })
        };
        match hits {
            Err(e) => failed.push(e.to_string()),
            Ok(hits) => {
                let mut subjects = vec![];
                for (path, line, column) in hits {
                    let subject = Subject::new(&base, &path, line, column)?;
                    if !subject.source(&mut out, &base)? {
                        return Ok(());
                    }
                    subjects.push(subject);
                }
                if !also.is_empty() {
                    emit(&mut out, "also declared at:")?;
                    for row in also.iter().take(20) {
                        emit(&mut out, &format!("  {row}"))?;
                    }
                }
                if !options.source && !context(&mut out, &base, &subjects, &scope)? {
                    return Ok(());
                }
            }
        }
    }
    finish(&mut out)?;
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}
