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

const USAGE: &str = "st show NAME|FILE|path:line... [-s] [-n] [--within DIR]";
const TEXT: &str = "Print whole declarations, then by name where each is used, the tests that mention it, and what it uses: short declarations in full, others as signatures. NAME can be qualified (Heap.Delete) or use * (Heap.*). With a FILE, list what it declares.\n-s  only the source\n-n  with line numbers";
/// Longer functions are shown in part.
const BODY: usize = 420;
const PART: usize = 300;
const USES: usize = 12;
const TESTS: usize = 6;
const GUESSES: usize = 3;
/// Further uses given as line numbers only.
const BRIEF: usize = 90;
const PARTS: usize = 16;
/// Lines of other declarations printed with it, and the most for one.
const SOURCE: usize = 60;
const SMALL: usize = 14;
/// Declarations printed in full for one name.
const SHOWN: usize = 3;
const TIME: Duration = Duration::from_millis(2500);

pub fn short(text: &str, limit: usize) -> String {
    let text = text.trim();
    let mut out: String = text.chars().take(limit).collect();
    if out.len() < text.len() {
        out += "…";
    }
    out
}

/// The declaration up to its body, on one line.
pub fn signature(text: &str, d: &Decl) -> String {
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

    fn source(&self, out: &mut impl Write, base: &Base, numbers: bool) -> Result<bool> {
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
            let row = if numbers {
                &format!("{}\t{line}", i + 1)
            } else {
                line
            };
            if !emit(out, row)? {
                return Ok(false);
            }
        }
        if long {
            emit(out, &format!("… {path}:{}-{last} left out", stop + 1))?;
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
    /// What stands before the name looks like the type it belongs to.
    likely: bool,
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

/// The line of a use, and the rest of its call when that goes on below.
fn statement(text: &str, leaf: Node<'_>, start: usize) -> String {
    let mut end = leaf.end_byte();
    let mut node = leaf;
    while let Some(up) = node.parent() {
        let called = up.child_by_field_name("function");
        if matches!(up.kind(), "call" | "call_expression") && called.is_some_and(|f| f == node) {
            end = up.end_byte();
            break;
        }
        // Past the arguments of another call the name is no longer the callee.
        if up.start_byte() < start || up.kind().contains("argument") {
            break;
        }
        node = up;
    }
    let stop = text[end..].find('\n').map_or(text.len(), |i| end + i);
    let mut out = String::new();
    for line in text[start..stop].lines().map(str::trim) {
        if !out.is_empty()
            && !out.ends_with(['(', '[', '{'])
            && !line.starts_with([')', ']', '}', '.'])
        {
            out.push(' ');
        }
        out += line;
    }
    out
}

/// Whether a test file is named after the file it should cover.
fn kin(test: &str, path: &str) -> bool {
    let stem = stem(path);
    !stem.is_empty()
        && test.split('/').any(|part| {
            let part = part.split('.').next().unwrap_or_default();
            let part = part.strip_prefix("test_").unwrap_or(part);
            let part = part.strip_suffix("_test").unwrap_or(part);
            part == stem || part.strip_suffix("_tests") == Some(stem)
        })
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
    // Go names in lower case belong to their package.
    let own = folder(&subject.path);
    let private = lang == Some(Lang::Go) && name.starts_with(char::is_lowercase);
    let accepts = |rel: &str| {
        Lang::of(Path::new(rel)) == lang
            && scope.accepts(rel)
            && (!local || homes.contains(rel))
            && (!private || folder(rel) == own)
    };
    // A field is also named where a value is built, as in Point { x: 1 }.
    let set = |text: &str, i: usize| {
        let after = text[i + name.len()..].trim_start();
        after.starts_with(':') && !after.starts_with("::")
    };
    let whole = |text: &str, i: usize| {
        !text[..i].ends_with(word)
            && !text[i + name.len()..].starts_with(word)
            && (!member || text[..i].ends_with(['.', ':']) || d.detail && set(text, i))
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
            !(is_test(path) && kin(path, &subject.path)),
            !known,
            near(path),
            path.clone(),
        )
    });
    let mut out: Vec<Use> = vec![];
    let mut left = 0;
    for (n, (path, _)) in files.iter().enumerate() {
        let tests = out.iter().filter(|u| u.test).count();
        if tests >= 4 * TESTS && out.len() - tests >= USES + BRIEF
            || n > 0 && began.elapsed() > TIME
        {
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
            // A parameter or variable with a type looks like a field.
            if member && !text[..i].ends_with(['.', ':']) && leaf.kind() == "identifier" {
                continue;
            }
            let (line, _, column) = place(&text, i);
            let row = statement(&text, leaf, i - column);
            if out
                .last()
                .is_some_and(|u| u.path == *path && u.line == line)
            {
                continue;
            }
            let label = index.around(i).map(Decl::label).unwrap_or_default();
            let on = receiver(&text[..i]);
            let owner = d.path.iter().rev().nth(1).filter(|_| !on.is_empty());
            // os.mkdir is not a method of anything.
            if owner.is_some() && lang == Some(Lang::Python) && module_name(&text, on) {
                continue;
            }
            let likely = owner.is_none_or(|owner| match on {
                "self" | "this" | "Self" => label.split('.').any(|part| part == owner),
                _ => alike(on, owner),
            });
            let inside = |part: &str| matches!(part, "test" | "tests") || part.ends_with("_tests");
            out.push(Use {
                likely,
                path: path.clone(),
                line,
                test: is_test(path) || label.split('.').any(inside),
                label,
                text: short(&row, 150),
            });
        }
    }
    out.sort_by_key(|u| !u.likely);
    (out, left)
}

/// The last name before a dot or a path separator.
fn receiver(before: &str) -> &str {
    let Some(before) = before.strip_suffix('.').or(before.strip_suffix("::")) else {
        return "";
    };
    let before = before.trim_end_matches(['?', '!', ')', '(']);
    let word = |c: char| c == '_' || c.is_alphanumeric();
    let from = before.trim_end_matches(word).len();
    &before[from..]
}

/// Whether a Python file imports a whole module under this name.
fn module_name(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        line.trim_start()
            .strip_prefix("import ")
            .is_some_and(|list| {
                list.split(',')
                    .any(|part| part.split_whitespace().last() == Some(name))
            })
    })
}

/// Whether a variable name says which type it holds, as zip_file and zf do
/// for ZipFile.
fn alike(name: &str, owner: &str) -> bool {
    let list = |text: &str| {
        let mut out = vec![];
        crate::find::words(text, |_, part| {
            out.push(String::from_utf8_lossy(part).to_lowercase());
        });
        out
    };
    let owner = list(owner);
    let initials: String = owner
        .iter()
        .filter_map(|part| part.chars().next())
        .collect();
    list(name).iter().any(|a| {
        let mut own = owner.iter();
        initials.starts_with(a.as_str()) && (a.len() == 1 || *a == initials)
            || own.any(|b| {
                a == b || a.len() > 2 && b.starts_with(a) || b.len() > 2 && a.starts_with(b)
            })
    })
}

/// What a call names, and what stands before it: nothing, a path such as
/// Self or module::Type, or a dot and the receiver.
fn callee(node: Node<'_>, text: &str) -> Option<(String, String)> {
    if !matches!(node.kind(), "call_expression" | "call") {
        return None;
    }
    let mut f = node.child_by_field_name("function")?;
    if f.kind() == "generic_function" {
        f = f.child_by_field_name("function")?;
    }
    let part = |field: &str| f.child_by_field_name(field).map(|n| &text[n.byte_range()]);
    let last = |from: Option<&str>| {
        let from = from.unwrap_or_default().trim_end_matches(['?', '!']);
        let from = from.rsplit(['.', ' ', '\n']).next().unwrap_or_default();
        format!(".{from}")
    };
    let (from, name) = match f.kind() {
        "identifier" => (String::new(), &text[f.byte_range()]),
        "scoped_identifier" => (part("path").unwrap_or_default().to_owned(), part("name")?),
        "field_expression" => (last(part("value")), part("field")?),
        "selector_expression" => (last(part("operand")), part("field")?),
        "member_expression" => (last(part("object")), part("property")?),
        "attribute" => (last(part("object")), part("attribute")?),
        _ => return None,
    };
    Some((from, name.to_owned()))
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
    "startswith",
    "endswith",
    "strip",
    "lstrip",
    "rstrip",
    "ljust",
    "rjust",
    "encode",
    "decode",
    "upper",
    "lower",
    "splitlines",
    "isdigit",
    "endsWith",
    "forEach",
    "flatMap",
    "start",
    "end",
    "run",
    "id",
];

/// A declaration that the shown one depends on.
#[derive(Clone)]
struct Part {
    path: String,
    lines: (usize, usize),
    sign: String,
    /// The text, when it is short.
    source: Option<String>,
    owner: Vec<String>,
    name: String,
}

impl Part {
    fn new(path: &str, text: &str, d: &Decl) -> Self {
        let from = text[..d.span.start].rfind('\n').map_or(0, |i| i + 1);
        let small = d.lines.1 - d.lines.0 < SMALL && d.span.len() < 900;
        Self {
            path: path.to_owned(),
            lines: d.lines,
            sign: signature(text, d),
            source: small.then(|| text[from..d.span.end].to_owned()),
            owner: d.path[..d.path.len() - 1].to_vec(),
            name: d.name().to_owned(),
        }
    }
}

/// Every name a declaration depends on, with what stands before it, and the
/// names its file imports.
fn wanted(subject: &Subject) -> (Vec<(String, String)>, HashSet<String>) {
    let d = subject.decl();
    let text = &subject.text;
    let mut wanted: Vec<(String, String)> = vec![];
    let mut imported = HashSet::new();
    let Some(tree) = parse(Path::new(&subject.path), text) else {
        return (wanted, imported);
    };
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if imports(node) {
            let mut leaves = vec![node];
            while let Some(n) = leaves.pop() {
                if n.named_child_count() == 0 {
                    imported.insert(text[n.byte_range()].to_owned());
                }
                leaves.extend(n.named_children(&mut n.walk()));
            }
            continue;
        }
        let inside = node.end_byte() > d.span.start && node.start_byte() < d.span.end;
        if inside && node.start_byte() >= d.span.start && node.start_byte() != d.at {
            let leaf = matches!(node.kind(), "identifier" | "type_identifier");
            let of_file = |name: &str| {
                let mut all = subject.index.decls.iter();
                all.any(|o| o.path.len() == 1 && o.name() == name && !d.span.contains(&o.at))
            };
            let found = match callee(node, text) {
                Some((from, name)) => {
                    let list = if from.is_empty() { BUILT_IN } else { COMMON };
                    (name.len() > 2 && !list.contains(&name.as_str())).then_some((from, name))
                }
                None if leaf && of_file(&text[node.byte_range()]) => {
                    Some((String::new(), text[node.byte_range()].to_owned()))
                }
                None => None,
            };
            if let Some((from, name)) = found
                && name != d.name()
                && !wanted.iter().any(|(_, n)| *n == name)
            {
                wanted.push((from, name));
            }
        }
        // Imports can stand anywhere, but most of the file is of no interest.
        if inside || node.parent().is_none() || node.kind().contains("import") {
            let mut children: Vec<_> = node.named_children(&mut node.walk()).collect();
            children.reverse();
            stack.extend(children);
        }
    }
    (wanted, imported)
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The name a file is known by: its own, or its folder's.
fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or_default();
    let stem = file.split('.').next().unwrap_or_default();
    if matches!(stem, "__init__" | "mod" | "index" | "lib" | "main") {
        folder(path).rsplit('/').next().unwrap_or_default()
    } else {
        stem
    }
}

/// What the declarations call, and the constants and types of their own files
/// that they mention, when the name leaves little doubt about which is meant.
fn parts(base: &Base, subjects: &[Subject]) -> Vec<Part> {
    let Some(first) = subjects.first() else {
        return vec![];
    };
    let lang = Lang::of(Path::new(&first.path));
    let needs: Vec<_> = subjects.iter().map(wanted).collect();
    // A plain call to a function in the same file needs no search.
    let mut rest: Vec<&str> = vec![];
    for (subject, (wanted, _)) in subjects.iter().zip(&needs) {
        for (from, name) in wanted {
            let mut all = subject.index.decls.iter();
            let near = !from.starts_with('.') && all.any(|o| o.name() == name);
            if !near && !rest.contains(&name.as_str()) {
                rest.push(name);
            }
        }
    }
    let mut found: HashMap<String, Vec<Part>> = HashMap::new();
    if let Ok(any) = aho_corasick::AhoCorasick::new(&rest)
        && !rest.is_empty()
    {
        let look = |hits: &mut Vec<Part>, rel: &str, text: &str| {
            let near: HashSet<usize> = any
                .find_overlapping_iter(text)
                .map(|m| m.pattern().as_usize())
                .collect();
            if !near.iter().any(|&i| may_declare(text, rest[i], rest[i])) {
                return;
            }
            if let Some(index) = Index::new(Path::new(rel), text, |_| false) {
                let named = index.decls.iter().filter(|d| rest.contains(&d.name()));
                hits.extend(named.map(|d| Part::new(rel, text, d)));
            }
        };
        let accepts = |rel: &str| Lang::of(Path::new(rel)) == lang && !is_test(rel);
        for part in search(&base.root, "", accepts, look)
            .0
            .into_iter()
            .flatten()
        {
            found.entry(part.name.clone()).or_default().push(part);
        }
    }
    let mut out = vec![];
    for (subject, (wanted, imported)) in subjects.iter().zip(&needs) {
        for (from, name) in wanted {
            let d = subject.decl();
            // A local variable of another function is no candidate.
            let near = subject.index.decls.iter().filter(|o| {
                (!o.detail || o.path.len() == 1) && !d.span.contains(&o.at) && o.name() == name
            });
            let mut rows: Vec<Part> = near
                .map(|o| Part::new(&subject.path, &subject.text, o))
                .collect();
            let far = found.get(name).into_iter().flatten();
            rows.extend(far.filter(|p| p.path != subject.path).cloned());
            rows = choose(subject, from, imported, name, rows);
            if rows.len() == 1 {
                out.extend(rows);
            }
        }
    }
    out
}

fn choose(
    subject: &Subject,
    from: &str,
    imported: &HashSet<String>,
    name: &str,
    mut rows: Vec<Part>,
) -> Vec<Part> {
    let lang = Lang::of(Path::new(&subject.path));
    let package = |path: &str| {
        path.split('/')
            .take(2)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let near = |f: &Part| package(&f.path) == package(&subject.path);
    let here = |f: &Part| f.path == subject.path;
    let own = subject.decl().path.iter().rev().nth(1);
    let holder = |f: &Part| f.owner.last().cloned().unwrap_or_default();
    let module = |f: &Part, name: &str| stem(&f.path) == name;
    if let Some(on) = from.strip_prefix('.') {
        let mine = |f: &Part| here(f) && f.owner.last() == own;
        if matches!(on, "self" | "this" | "cls") && rows.iter().any(mine) {
            rows.retain(mine);
        } else {
            let evidence = |f: &Part| match lang {
                Some(Lang::Go | Lang::Rust) => {
                    here(f) || near(f) || subject.text.contains(&holder(f))
                }
                Some(Lang::Python) => here(f) || subject.text.contains(&holder(f)),
                _ => alike(on, &holder(f)) || alike(on, stem(&f.path)),
            };
            rows.retain(|f| module(f, on) || !f.owner.is_empty() && evidence(f));
        }
    } else if from.is_empty() {
        let globs = lang == Some(Lang::Rust) && subject.text.contains("::*");
        let known = imported.contains(name) || globs;
        if rows.iter().any(here) {
            rows.retain(here);
        } else if lang == Some(Lang::Go) {
            rows.retain(|f| folder(&f.path) == folder(&subject.path));
        } else {
            rows.retain(|f| known && f.owner.is_empty());
        }
    } else {
        let kind = from.rsplit("::").next().unwrap_or_default();
        rows.retain(|f| match kind {
            "Self" => f.owner.last() == own,
            _ => holder(f) == kind || module(f, kind),
        });
    }
    if rows.len() > 1 && rows.iter().any(near) {
        rows.retain(near);
    }
    rows
}

fn context(
    out: &mut impl Write,
    base: &Base,
    subjects: &[Subject],
    scope: &Scope,
    names: usize,
) -> Result<bool> {
    let share = |limit: usize| limit.div_ceil(names.clamp(1, 4));
    let mut list: Vec<Part> = parts(base, subjects);
    let mut seen = HashSet::new();
    list.retain(|p| seen.insert((p.path.clone(), p.lines)));
    let shown = |p: &Part| {
        subjects
            .iter()
            .any(|s| s.path == p.path && s.decl().lines == p.lines)
    };
    list.retain(|p| !shown(p));
    if !list.is_empty() {
        emit(out, "it uses:")?;
        let (mut left, limit) = (share(SOURCE), share(PARTS));
        for p in list.iter().take(limit) {
            let place = format!("{}:{}", base.show(&p.path), p.lines.0);
            let count = p.lines.1 + 1 - p.lines.0;
            match p.source.as_ref().filter(|_| count <= left && count > 1) {
                Some(source) => {
                    left -= count;
                    let block = format!("  {place}-{}\n{source}", p.lines.1);
                    if !emit(out, &block)? {
                        return Ok(false);
                    }
                }
                None if count == 1 => {
                    let line = p.source.as_ref().map_or(p.sign.as_str(), |s| s.trim());
                    emit(out, &format!("  {place} {}", short(line, 170)))?;
                }
                None => {
                    emit(out, &format!("  {place}-{} {}", p.lines.1, p.sign))?;
                }
            }
        }
        if list.len() > limit {
            emit(out, &format!("  {} more", list.len() - limit))?;
        }
    }
    let (rows, left) = uses(base, subjects, scope);
    let (tests, code): (Vec<_>, Vec<_>) = rows.iter().partition(|u| u.test);
    for (list, what, limit) in [(code, "used", share(USES)), (tests, "tests", share(TESTS))] {
        if list.is_empty() {
            continue;
        }
        // Next to likely uses, a few that share only the name are enough.
        let sure = list.iter().filter(|u| u.likely).count();
        let limit = if sure == 0 {
            limit
        } else {
            limit.min(sure + GUESSES)
        };
        let mut title = format!("{what} {}", list.len());
        if list.len() > limit {
            title += &format!(", first {limit}");
        }
        if left > 0 {
            title += &format!(", {left} files not searched");
        }
        emit(out, &format!("{title}:"))?;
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
        if what == "used" && names == 1 {
            let rest = list.iter().skip(limit).take(BRIEF).copied();
            let (likely, others): (Vec<&Use>, Vec<&Use>) = rest.partition(|u| u.likely);
            let mut rows = brief(base, &likely);
            if !others.is_empty() {
                rows.push("  same name, maybe another symbol:".into());
                rows.extend(brief(base, &others));
            }
            for row in rows {
                if !emit(out, &row)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// One line for each file: the functions and in them the line numbers.
fn brief(base: &Base, rest: &[&Use]) -> Vec<String> {
    let mut files: Vec<(&str, Vec<(&str, String)>)> = vec![];
    for u in rest {
        if files.last().is_none_or(|(path, _)| *path != u.path) {
            files.push((&u.path, vec![]));
        }
        let Some((_, list)) = files.last_mut() else {
            continue;
        };
        match list.last_mut() {
            Some((label, lines)) if *label == u.label => *lines += &format!(" {}", u.line),
            _ => list.push((&u.label, u.line.to_string())),
        }
    }
    let one = |(label, lines): &(&str, String)| format!("{label} {lines}").trim().to_owned();
    files
        .iter()
        .map(|(path, list)| {
            let list: Vec<_> = list.iter().map(one).collect();
            format!("  {}: {}", base.show(path), list.join(", "))
        })
        .collect()
}

pub fn cli(args: &[String]) -> Result<()> {
    let flags = ["--source", "--within", "--no-tests", "--numbers"];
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
                    "no declaration of {word}. Try st find {}",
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
                    if !subject.source(&mut out, &base, options.numbers)? {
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
                if !options.source
                    && !context(&mut out, &base, &subjects, &scope, options.words.len())?
                {
                    return Ok(());
                }
            }
        }
    }
    finish(&mut out)?;
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}
