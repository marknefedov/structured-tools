//! Turn what an agent types into one declaration or position.
use crate::daemon::Client;
use crate::index::{Decl, Index, Lang, glob, matches, place, segments};
use crate::lsp::{items, normalize, position as coordinates, real, relative};
use crate::{Result, scan};
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{self, BufRead};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const LISTED: usize = 20;

pub const HELP: &str = "TARGET is a name such as Heap.Delete or parseUrl, looked up in the whole repository, or FILE NAME, or a position such as src/a.go:12:6 as printed by rg --vimgrep and by these commands. - reads targets from standard input, one per line.";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    /// Relative to the root, with forward slashes.
    pub path: String,
    /// Zero-based line and byte column.
    pub line: usize,
    pub column: usize,
    pub label: String,
    /// The position is the declaration itself, not a use.
    pub declared: bool,
}

impl Target {
    pub fn name(&self) -> &str {
        self.label.rsplit('.').next().unwrap_or_default()
    }
}

pub struct Hit {
    pub path: String,
    /// One-based.
    pub line: usize,
    pub column: usize,
    pub text: String,
    pub decl: Decl,
}

/// The directory given with --root, in place of the enclosing repository.
pub static ROOT: OnceLock<String> = OnceLock::new();

/// The repository and how its paths look from the current directory.
pub struct Base {
    pub root: PathBuf,
    cwd: PathBuf,
    /// Names whose choice between declarations was already explained.
    told: RefCell<HashSet<String>>,
}

impl Base {
    pub fn find() -> Result<Self> {
        let cwd = real(&std::env::current_dir()?)?;
        let root = match ROOT.get() {
            Some(dir) => real(Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?,
            None => {
                let root = cwd.ancestors().find(|d| d.join(".git").exists());
                root.unwrap_or(&cwd).to_owned()
            }
        };
        Ok(Self {
            root,
            cwd,
            told: RefCell::default(),
        })
    }

    pub fn show(&self, rel: &str) -> String {
        let Ok(up) = self.cwd.strip_prefix(&self.root) else {
            return self.root.join(rel).display().to_string();
        };
        let mut up: Vec<Component> = up.components().collect();
        up.reverse();
        let mut path = Path::new(rel).components().peekable();
        while path.peek().is_some() && up.last() == path.peek() {
            up.pop();
            path.next();
        }
        let out: PathBuf = up
            .iter()
            .map(|_| Component::ParentDir)
            .chain(path)
            .collect();
        out.to_string_lossy().replace('\\', "/")
    }

    /// Accept a path as printed here, or one relative to the root.
    pub fn file(&self, raw: &str) -> Option<String> {
        [&self.cwd, &self.root].iter().find_map(|dir| {
            let path = normalize(&dir.join(raw));
            relative(&self.root, &path.is_file().then_some(path)?)
        })
    }

    pub fn dir(&self, raw: &str) -> Result<String> {
        let found = [&self.cwd, &self.root].iter().find_map(|dir| {
            let path = normalize(&dir.join(raw));
            path.is_dir().then_some(path)
        });
        let path = found.ok_or_else(|| format!("no directory {raw}"))?;
        relative(&self.root, &path)
            .ok_or_else(|| format!("{raw} is outside {}", self.root.display()).into())
    }

    pub fn read(&self, rel: &str) -> Result<String> {
        let path = self.root.join(rel);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn row(&self, hit: &Hit) -> String {
        format!(
            "{}:{}:{}:{}",
            self.show(&hit.path),
            hit.line,
            hit.column + 1,
            hit.text
        )
    }
}

pub fn is_test(path: &str) -> bool {
    let (dirs, file) = path.rsplit_once('/').unwrap_or(("", path));
    let mut dirs = dirs.split('/');
    if file.ends_with(".go") {
        return file.ends_with("_test.go") || dirs.any(|d| d == "testdata");
    }
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    dirs.any(|d| matches!(d, "test" | "tests" | "__tests__" | "testdata" | "testkit"))
        || stem.starts_with("test_")
        || stem.starts_with("tests_")
        || matches!(stem, "test" | "tests" | "conftest")
        || ["_test", "_tests", ".test", ".spec", ".e2e"]
            .iter()
            .any(|s| stem.ends_with(s))
}

/// Limits on which files count.
#[derive(Clone, Default)]
pub struct Scope {
    pub within: Option<String>,
    pub no_tests: bool,
}

impl Scope {
    pub fn accepts(&self, rel: &str) -> bool {
        let inside = |dir: &String| {
            dir.is_empty()
                || rel
                    .strip_prefix(dir.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        };
        self.within.as_ref().is_none_or(inside) && !(self.no_tests && is_test(rel))
    }
    pub fn any(&self) -> bool {
        self.within.is_none() && !self.no_tests
    }
}

/// Every declaration with this name, and whether some files were skipped.
pub fn declarations(base: &Base, name: &str, scope: &Scope) -> Result<(Vec<Hit>, bool)> {
    let query = segments(name);
    let (hits, partial) = search_names(base, &query, scope)?;
    let bare = |h: &Hit| h.decl.head >= h.decl.span.end;
    if query.len() < 2 || !hits.iter().all(bare) {
        return Ok((hits, partial));
    }
    // The first parts may name the file or a folder, as in http.Server. An
    // interface can stand next to the code behind it in the same way.
    let (mut hits, partial) = search_names(base, &query[query.len() - 1..], scope)?;
    hits.retain(|h| {
        let file = h.path.split(['/', '.']);
        let known: Vec<&str> = file.chain(h.decl.path.iter().map(String::as_str)).collect();
        let mut above = query[..query.len() - 1].iter();
        above.all(|part| known.contains(&part.as_str()))
    });
    Ok((hits, partial))
}

fn search_names(base: &Base, query: &[String], scope: &Scope) -> Result<(Vec<Hit>, bool)> {
    let last = query.last().ok_or("expected a name")?;
    // A literal part of the name keeps most files from being parsed.
    let needle = last.split('*').max_by_key(|s| s.len()).unwrap_or_default();
    let (parts, partial) = scan::search(
        &base.root,
        needle,
        |rel| scope.accepts(rel),
        |hits: &mut Vec<Hit>, rel, text| {
            let near = |s: &String| s.contains('*') || text.contains(s.as_str());
            if !query.iter().all(near) || !may_declare(text, needle, last) {
                return;
            }
            let Some(index) = Index::new(Path::new(rel), text, |n| glob(last, n)) else {
                return;
            };
            hits.extend(index.find(query).into_iter().map(|d| hit(rel, text, d)));
        },
    );
    let mut hits: Vec<_> = parts.into_iter().flatten().collect();
    hits.sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
    Ok((hits, partial))
}

// Parsing every file that mentions a common name takes seconds in a large
// repository. A declared name starts its line or follows a keyword.
pub fn may_declare(text: &str, needle: &str, name: &str) -> bool {
    const BEFORE: &[&str] = &[
        "func",
        "type",
        "var",
        "const",
        "let",
        "fn",
        "struct",
        "enum",
        "union",
        "trait",
        "mod",
        "static",
        "mut",
        "macro_rules!",
        "class",
        "def",
        "interface",
        "function",
        "function*",
        "namespace",
        "module",
        "async",
        "pub",
        "public",
        "private",
        "protected",
        "readonly",
        "abstract",
        "override",
        "declare",
        "get",
        "set",
        "accessor",
        "*",
    ];
    let word = |c: char| c == '_' || c == '$' || c == '#' || c.is_alphanumeric();
    text.match_indices(needle).any(|(i, _)| {
        let start = text[..i].trim_end_matches(word).len();
        let tail = &text[start..];
        let whole = &tail[..tail.find(|c| !word(c)).unwrap_or(tail.len())];
        if !glob(name, whole) && !glob(name, whole.trim_start_matches('#')) {
            return false;
        }
        let line = text[..start].rfind('\n').map_or(0, |n| n + 1);
        let before = text[line..start].trim();
        let last = before.split_whitespace().next_back().unwrap_or_default();
        let list = || {
            let first = before.split_whitespace().next().unwrap_or_default();
            matches!(first, "const" | "var" | "let" | "export")
                || before
                    .trim_end_matches(',')
                    .split(", ")
                    .all(|p| p.chars().all(word))
        };
        before.is_empty()
            || BEFORE.contains(&last)
            || last.ends_with(')') && (before.starts_with("func") || before.starts_with("pub"))
            || last.ends_with(',') && list()
    })
}

fn hit(rel: &str, text: &str, decl: &Decl) -> Hit {
    let (line, row, column) = place(text, decl.at);
    Hit {
        path: rel.to_owned(),
        line,
        column,
        text: row.to_owned(),
        decl: decl.clone(),
    }
}

// Prefer what a reader would mean: functions and types over fields, code over
// test fakes, source over type stubs. Anything still ambiguous is an error.
fn choose(mut hits: Vec<Hit>) -> std::result::Result<(Hit, usize), Vec<Hit>> {
    let total = hits.len();
    let rules: [fn(&Hit) -> bool; 3] = [
        |h| !h.decl.detail,
        |h| !is_test(&h.path),
        |h| !h.path.ends_with(".d.ts") && !h.path.ends_with(".pyi"),
    ];
    for keep in rules {
        if hits.iter().any(keep) {
            hits.retain(keep);
        }
    }
    // Overloads and cfg variants repeat one name in one file.
    let same = |h: &Hit| h.path == hits[0].path && h.decl.path == hits[0].decl.path;
    if !hits.is_empty() && hits.iter().all(same) {
        return Ok((hits.swap_remove(0), total - 1));
    }
    Err(hits)
}

fn declared(hit: &Hit) -> Target {
    Target {
        path: hit.path.clone(),
        line: hit.line - 1,
        column: hit.column,
        label: hit.decl.label(),
        declared: true,
    }
}

// path:line and path:line:col, with or without the text after them.
fn position(base: &Base, raw: &str) -> Option<(String, usize, Option<usize>)> {
    // Paths can contain colons, so try each one.
    raw.match_indices(':').find_map(|(i, _)| {
        let mut rest = raw[i + 1..].splitn(3, ':');
        let number = |s: Option<&str>| s?.parse::<usize>().ok()?.checked_sub(1);
        let line = number(rest.next())?;
        let path = base.file(&raw[..i])?;
        Some((path, line, number(rest.next())))
    })
}

pub fn find(base: &Base, raw: &str) -> Result<Target> {
    match position(base, raw) {
        Some((path, line, column)) => at(base, path, line, column),
        None => named(base, raw),
    }
}

fn at(base: &Base, path: String, line: usize, column: Option<usize>) -> Result<Target> {
    let text = base.read(&path)?;
    let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
    let row = text[start..].lines().next().unwrap_or_default();
    ensure!(
        text.lines().count() > line,
        "{path} has no line {}",
        line + 1
    );
    let index = Index::new(Path::new(&path), &text, |_| true);
    // Without a column, take the declaration on that line.
    let own = index.iter().flat_map(|i| &i.decls).find(|d| match column {
        Some(c) => d.at == start + c,
        None => (start..=start + row.len()).contains(&d.at),
    });
    if let Some(d) = own {
        return Ok(Target {
            column: d.at - start,
            label: d.label(),
            path,
            line,
            declared: true,
        });
    }
    let column = column.ok_or_else(|| {
        format!(
            "no declaration on {}:{}, add a column",
            base.show(&path),
            line + 1
        )
    })?;
    let word = |c: char| Lang::of(Path::new(&path)).unwrap_or(Lang::Script).word(c);
    let tail = row
        .get(column..)
        .unwrap_or_default()
        .trim_start_matches('#');
    let label = &tail[..tail.find(|c| !word(c)).unwrap_or(tail.len())];
    ensure!(
        !label.is_empty(),
        "no name at {}:{}:{}",
        base.show(&path),
        line + 1,
        column + 1
    );
    Ok(Target {
        label: label.to_owned(),
        path,
        line,
        column,
        declared: false,
    })
}

fn ambiguous(base: &Base, name: &str, hits: &[Hit]) -> String {
    let mut out = format!(
        "{name} has {} declarations. Add the type, or pass one of these positions",
        hits.len()
    );
    for hit in hits.iter().take(LISTED) {
        out += &format!("\n{}", base.row(hit));
    }
    if hits.len() > LISTED {
        out += &format!("\n{} more, see st def {name}", hits.len() - LISTED);
    }
    out
}

fn named(base: &Base, name: &str) -> Result<Target> {
    let (hits, _) = declarations(base, name, &Scope::default())?;
    if hits.is_empty() {
        let last = segments(name).pop().unwrap_or_default();
        return Err(format!(
            "no declaration of {name}. Try st def '*{last}*'. Other languages need FILE NAME or path:line:col"
        )
        .into());
    }
    match choose(hits) {
        Ok((hit, 0)) => Ok(declared(&hit)),
        Ok((hit, others)) => {
            if base.told.borrow_mut().insert(name.to_owned()) {
                let s = if others == 1 { "" } else { "s" };
                eprintln!(
                    "{name}: using {}:{} ({others} other declaration{s}, see st def {name})",
                    base.show(&hit.path),
                    hit.line
                );
            }
            Ok(declared(&hit))
        }
        Err(hits) => Err(ambiguous(base, name, &hits).into()),
    }
}

fn in_file(base: &Base, client: &mut Client, path: &str, name: &str) -> Result<Target> {
    let text = base.read(path)?;
    let query = segments(name);
    let last = query.last().ok_or("expected a name")?;
    if let Some(index) = Index::new(Path::new(path), &text, |n| n == last) {
        let hits: Vec<_> = index
            .find(&query)
            .into_iter()
            .map(|d| hit(path, &text, d))
            .collect();
        ensure!(!hits.is_empty(), "no declaration of {name} in {path}");
        return match choose(hits) {
            Ok((hit, _)) => Ok(declared(&hit)),
            Err(hits) => Err(ambiguous(base, name, &hits).into()),
        };
    }
    // Ask the server about languages without a grammar here.
    let file = base.root.join(path);
    let (data, encoding) = client.ask(
        &file,
        None,
        "textDocument/documentSymbol",
        serde_json::Value::Null,
    )?;
    let mut found = vec![];
    let mut stack: Vec<_> = items(&data).iter().map(|s| (vec![], s)).collect();
    while let Some((mut full, row)) = stack.pop() {
        full.extend(segments(row["name"].as_str().unwrap_or_default()));
        let range = row
            .get("selectionRange")
            .unwrap_or(&row["location"]["range"]);
        if matches(&query, &full)
            && let Some((line, column)) = coordinates(&range["start"])
        {
            found.push((line, column, full.join(".")));
        }
        stack.extend(items(&row["children"]).iter().map(|c| (full.clone(), c)));
    }
    found.sort();
    let [(line, column, label)] = found.as_slice() else {
        return Err(format!(
            "{} declarations of {name} in {path}, pass a position",
            found.len()
        )
        .into());
    };
    let row = text.lines().nth(*line).unwrap_or_default();
    Ok(Target {
        path: path.to_owned(),
        line: *line,
        column: encoding.byte(row, *column).unwrap_or(0),
        label: label.clone(),
        declared: true,
    })
}

/// Resolve every argument. FILE NAME... looks each name up in that file.
pub fn targets(
    base: &Base,
    client: &mut Client,
    words: &[String],
) -> Vec<(String, Result<Target>)> {
    if let [first, names @ ..] = words
        && !names.is_empty()
        && let Some(file) = base.file(first)
        && !names.iter().any(|n| n == "-" || base.file(n).is_some())
    {
        let find = |n: &String| (n.clone(), in_file(base, client, &file, n));
        return names.iter().map(find).collect();
    }
    let mut out = vec![];
    for word in words {
        if word != "-" {
            out.push((word.clone(), find(base, word)));
            continue;
        }
        for line in io::stdin().lock().lines().map_while(io::Result::ok) {
            // Rows can carry a label or a function in other columns.
            let cells = || line.split('\t').map(str::trim).filter(|c| !c.is_empty());
            let cell = cells()
                .find(|c| position(base, c).is_some())
                .or_else(|| cells().next());
            if let Some(cell) = cell {
                out.push((cell.to_owned(), find(base, cell)));
            }
        }
    }
    let mut seen = HashSet::new();
    out.retain(|(_, t)| t.as_ref().map_or(true, |t| seen.insert(t.clone())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(cwd: &str) -> Base {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        Base {
            cwd: root.join(cwd),
            root,
            told: RefCell::default(),
        }
    }

    #[test]
    fn positions_from_other_tools() {
        let base = base("src");
        for (raw, want) in [
            ("target.rs:3", Some((2, None))),
            ("target.rs:3:7", Some((2, Some(6)))),
            ("src/target.rs:3:7:fn x(a: 1)", Some((2, Some(6)))),
            ("../src/target.rs:3:fn x()", Some((2, None))),
            ("target.rs:0", None),
            ("missing.rs:3", None),
            ("Type::method", None),
            ("target.rs", None),
        ] {
            let want = want.map(|(l, c)| ("src/target.rs".to_owned(), l, c));
            assert_eq!(position(&base, raw), want, "{raw}");
        }
        assert_eq!(base.dir("../src").unwrap(), "src");
        assert_eq!(base.dir("src").unwrap(), "src");
        assert!(base.dir("../..").is_err() && base.dir("nowhere").is_err());
    }

    #[test]
    fn paths_follow_the_current_directory() {
        assert_eq!(base("").show("a/b.go"), "a/b.go");
        assert_eq!(base("a").show("a/b.go"), "b.go");
        assert_eq!(base("a/c").show("a/b.go"), "../b.go");
        assert_eq!(base("d/e").show("a/b.go"), "../../a/b.go");
    }

    #[test]
    fn test_files() {
        for path in [
            "p/a_test.go",
            "p/test_a.py",
            "src/tests.rs",
            "a.spec.ts",
            "__tests__/a.js",
            "testdata/a.go",
        ] {
            assert!(is_test(path), "{path}");
        }
        for path in [
            "testing.go",
            "test_a.go",
            "tests/a.go",
            "latest/a.rs",
            "contest.py",
        ] {
            assert!(!is_test(path), "{path}");
        }
        let scope = Scope {
            within: Some("a/b".into()),
            no_tests: true,
        };
        assert!(scope.accepts("a/b/c.go"));
        assert!(!scope.accepts("a/bc.go") && !scope.accepts("a/b/c_test.go"));
    }

    #[test]
    fn lines_that_can_declare() {
        for line in [
            "func (h *Heap[T]) run(x int)",
            "  run: string",
            "pub(crate) fn run()",
            "export const a = 1, run = 2",
            "\tA, run = 1, 2",
            "class A { async run() {} }",
            "    def run(self):",
            "const run = 1",
            "  #run = 1",
        ] {
            assert!(
                may_declare(&format!("x\n{line}\ny"), "run", "run"),
                "{line}"
            );
        }
        for line in [
            "x = run()",
            "a.run()",
            "return run",
            "f(a, run)",
            "if run {",
            "// run",
        ] {
            assert!(
                !may_declare(&format!("x\n{line}\ny"), "run", "run"),
                "{line}"
            );
        }
    }

    #[test]
    fn prefer_code_over_fakes_and_fields() {
        let hit = |path: &str, name: &str, detail| Hit {
            path: path.into(),
            line: 1,
            column: 0,
            text: String::new(),
            decl: Decl {
                path: segments(name),
                span: 0..1,
                lines: (1, 1),
                at: 0,
                head: 1,
                detail,
            },
        };
        let list = vec![
            hit("a_test.go", "T.Run", false),
            hit("a.go", "T.Run", false),
            hit("b.go", "O.Run", true),
        ];
        let (one, others) = choose(list).ok().unwrap();
        assert_eq!((one.path.as_str(), others), ("a.go", 2));
        assert!(choose(vec![hit("a.ts", "f", false), hit("a.ts", "f", false)]).is_ok());
        let two = vec![hit("a.go", "A.Run", false), hit("b.go", "B.Run", false)];
        assert_eq!(choose(two).err().unwrap().len(), 2);
    }
}
