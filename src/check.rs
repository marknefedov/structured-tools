//! Type-check an edit without building the project: the changed files, plus
//! the files that use a declaration whose signature changed.
use crate::index::{Decl, Index, Lang, place};
use crate::lsp::{Encoding, items, position};
use crate::query::Session;
use crate::scan;
use crate::target::{Scope, Target};
use crate::{Options, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};

pub const USAGE: &str = "st check [FILE...] [--warnings]";
// One wrong signature repeats the same message at every caller.
const ROWS: usize = 100;
const DEPENDENTS: usize = 400;
const NAMES: usize = 24;

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn paths(raw: &[u8]) -> impl Iterator<Item = String> {
    raw.split(|b| *b == 0)
        .filter_map(|p| std::str::from_utf8(p).ok())
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
}

/// A declaration that a caller could notice, and where it is now if it still
/// exists.
#[derive(Clone, Debug, PartialEq)]
struct Altered {
    label: String,
    at: Option<(usize, usize)>,
}

pub fn holds_members(keyword: &str) -> bool {
    [
        "class",
        "struct",
        "enum",
        "union",
        "trait",
        "impl",
        "interface",
        "type",
        "mod",
        "module",
        "namespace",
    ]
    .contains(&keyword.split('<').next().unwrap_or_default())
}

fn altered(path: &str, before: &str, after: &str) -> Vec<Altered> {
    type Headers = BTreeMap<String, (Vec<String>, (usize, usize))>;
    let headers = |text: &str| {
        let mut out = Headers::new();
        let index = Index::new(Path::new(path), text, |_| true);
        let decls = || index.iter().flat_map(|i| &i.decls);
        let functions: BTreeSet<_> = decls()
            .filter(|d| {
                !d.detail
                    && !text[d.span.start..d.at]
                        .split_whitespace()
                        .any(holds_members)
            })
            .map(|d| &d.path[..])
            .collect();
        // Nothing outside a function can use what it declares inside.
        let local = |d: &Decl| (1..d.path.len()).any(|n| functions.contains(&d.path[..n]));
        for d in decls().filter(|d| !local(d)) {
            let head = text[d.span.start..d.head.max(d.span.start)].split_whitespace();
            let (line, _, column) = place(text, d.at);
            out.entry(d.label())
                .or_insert((vec![], (line - 1, column)))
                .0
                .push(head.collect::<Vec<_>>().join(" "));
        }
        out
    };
    let now = headers(after);
    let mut out = vec![];
    for (label, (old, _)) in headers(before) {
        match now.get(&label) {
            Some((new, _)) if *new == old => {}
            found => out.push(Altered {
                label,
                at: found.map(|(_, at)| *at),
            }),
        }
    }
    out
}

// Files that still mention names that are gone.
fn mentions(
    root: &Path,
    lang: Lang,
    names: &BTreeSet<&str>,
    changed: &BTreeSet<String>,
) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for name in names.iter().take(NAMES) {
        let word = |c: char| lang.word(c);
        let (parts, _) = scan::search(
            root,
            name,
            |rel| Lang::of(Path::new(rel)) == Some(lang) && !changed.contains(rel),
            |hits: &mut Vec<(String, bool)>, rel, text| {
                let places = text.match_indices(name).filter(|(i, _)| {
                    !text[..*i].ends_with(word) && !text[i + name.len()..].starts_with(word)
                });
                // Comments and other declarations rarely follow a dot.
                let used = places.map(|(i, _)| text[..i].ends_with(['.', ':'])).max();
                hits.extend(used.map(|used| (rel.to_owned(), used)));
            },
        );
        for (path, used) in parts.into_iter().flatten() {
            *out.entry(path).or_default() |= used;
        }
    }
    out
}

pub fn cli(args: &[String]) -> Result<()> {
    let text = "Type-check an edit with the language server instead of a full build. Without FILE it takes the files changed since the last commit. It adds the files that use a function, type or field whose signature you changed or removed, so broken callers show up too. Prints path:line:col: error: message and exits 1 on errors. Run the project's own build and tests before you finish. rust-analyzer reports fewer errors than cargo check.";
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: {USAGE}\n{text}");
        return Ok(());
    }
    let options = Options::read(args, USAGE, &["--warnings"])?;
    let mut s = Session::new()?;
    let root = s.base.root.clone();
    let mut changed = BTreeSet::new();
    for word in &options.words {
        changed.insert(s.base.file(word).ok_or_else(|| format!("no file {word}"))?);
    }
    if changed.is_empty() {
        let diff = git(
            &root,
            &["diff", "--name-only", "-z", "--no-renames", "HEAD"],
        );
        let new = git(&root, &["ls-files", "-o", "-z", "--exclude-standard"]);
        let list = diff.ok_or("pass the files to check, no Git history here")?;
        changed.extend(paths(&list).chain(paths(&new.unwrap_or_default())));
    }
    changed.retain(|p| Lang::of(Path::new(p)).is_some() || !options.words.is_empty());
    ensure!(!changed.is_empty(), "no changed source files");
    let mut shown = BTreeSet::new();
    let mut extra = BTreeSet::new();
    let mut gone = vec![];
    for path in &changed {
        let Some(lang) = Lang::of(Path::new(path)) else {
            continue;
        };
        let Some(old) = git(&root, &["show", &format!("HEAD:{path}")]) else {
            continue;
        };
        let after = s.base.read(path).unwrap_or_default();
        for row in altered(path, &String::from_utf8_lossy(&old), &after) {
            shown.insert(row.label.clone());
            let Some((line, column)) = row.at else {
                gone.push((lang, row.label));
                continue;
            };
            let target = Target {
                path: path.clone(),
                line,
                column,
                label: row.label,
                declared: true,
            };
            let found = s.uses(&target, &Scope::default(), false, false)?;
            extra.extend(found.rows.into_iter().map(|r| r.path));
        }
    }
    let mut mentioned = BTreeMap::new();
    for lang in Lang::ALL {
        let names: BTreeSet<_> = gone
            .iter()
            .filter(|(l, _)| *l == lang)
            .filter_map(|(_, label)| label.rsplit('.').next())
            .collect();
        mentioned.extend(mentions(&root, lang, &names, &changed));
    }
    // Known users first, then likely ones, then any other mention.
    let doubt = |path: &String| match mentioned.get(path) {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    };
    let extra: BTreeSet<_> = extra.into_iter().chain(mentioned.keys().cloned()).collect();
    let mut extra: Vec<_> = extra.into_iter().filter(|p| !changed.contains(p)).collect();
    // Files next to an edit are the most likely to be affected.
    let near = |path: &str| {
        let shared = |other: &String| {
            let pairs = path.split('/').zip(other.split('/'));
            pairs.take_while(|(a, b)| a == b).count()
        };
        std::cmp::Reverse(changed.iter().map(shared).max().unwrap_or(0))
    };
    extra.sort_by_cached_key(|p| (doubt(p), near(p)));
    let left = extra.len().saturating_sub(DEPENDENTS);
    extra.truncate(DEPENDENTS);
    let list: Vec<_> = changed
        .iter()
        .filter(|p| root.join(p).is_file())
        .chain(&extra)
        .cloned()
        .collect();
    let files: Vec<_> = list.iter().map(|p| root.join(p)).collect();
    let own = files.len() - extra.len();
    let data = s.client.diagnostics(&files, own)?;
    let (mut errors, mut failed, mut printed, mut late, mut apart) = (0, 0, 0, 0, 0);
    let mut out = std::io::stdout().lock();
    for (path, file) in list.iter().zip(&files) {
        let report = &data[file.to_string_lossy().as_ref()];
        if let Some(why) = report["error"].as_str() {
            eprintln!("{}: not checked: {why}", s.base.show(path));
            failed += 1;
            continue;
        }
        if report["late"] == true {
            late += 1;
            continue;
        }
        if report["rows"].is_null() {
            apart += 1;
            continue;
        }
        let encoding = Encoding::parse(report["encoding"].as_str().unwrap_or_default());
        let text = s.base.read(path)?;
        let mut rows: Vec<_> = items(&report["rows"]).iter().collect();
        rows.sort_by_key(|r| position(&r["range"]["start"]));
        for row in rows {
            let level = match row["severity"].as_u64() {
                Some(1) | None => "error",
                Some(2) if options.warnings => "warning",
                _ => continue,
            };
            errors += usize::from(level == "error");
            let (line, column) = position(&row["range"]["start"]).unwrap_or((0, 0));
            let source = text.lines().nth(line).unwrap_or_default();
            let column = encoding.byte(source, column).unwrap_or(0) + 1;
            let message = row["message"].as_str().unwrap_or_default();
            let message: String = message.split_whitespace().collect::<Vec<_>>().join(" ");
            let message: String = message.chars().take(300).collect();
            printed += 1;
            if printed <= ROWS {
                let place = format!("{}:{}:{column}", s.base.show(path), line + 1);
                crate::query::emit(&mut out, &format!("{place}: {level}: {message}"))?;
            }
        }
    }
    let s1 = |n: usize| if n == 1 { "" } else { "s" };
    let mut note = format!("checked {own} changed file{}", s1(own));
    if !shown.is_empty() {
        let few: Vec<_> = shown.iter().take(8).map(String::as_str).collect();
        let more = if shown.len() > 8 { ", ..." } else { "" };
        note += &format!(
            " and {} other file{} using {}{more}",
            extra.len() - apart,
            s1(extra.len() - apart),
            few.join(", ")
        );
    }
    note += &format!(": {errors} error{}", s1(errors));
    if printed > ROWS {
        note += &format!(", showing the first {ROWS} lines");
    }
    if left > 0 {
        note += &format!(". {left} more files use them, run the project's build");
    }
    if late > 0 {
        note += &format!(
            ". {late} of these not reached in time. Run st check again or the project's build"
        );
    }
    eprintln!("{note}");
    ensure!(
        failed + late == 0 || errors > 0,
        "some files were not checked"
    );
    ensure!(failed == 0, "{failed} file{} not checked", s1(failed));
    if errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}

#[test]
fn signatures_that_callers_notice() {
    let before = "package p\nfunc A(x int) int { return x }\nfunc B() { old() }\ntype T struct { F int }\nfunc gone() {}\n";
    let after = "package p\nfunc A(x int, y int) int { return x }\nfunc B() { new() }\ntype T struct { F string }\nfunc added() {}\n";
    let rows = altered("a.go", before, after);
    let labels: Vec<_> = rows.iter().map(|r| (r.label.as_str(), r.at)).collect();
    assert_eq!(
        labels,
        [
            ("A", Some((1, 5))),
            ("T", Some((3, 5))),
            ("T.F", Some((3, 16))),
            ("gone", None)
        ]
    );
    assert!(altered("a.go", before, &before.replace("func B()", "func  B()")).is_empty());
    let nested =
        "class A { m() { const f = () => 1; } g = () => 1; }\nnamespace N { export const h = 1; }";
    let rows = altered("a.ts", nested, &nested.replace('1', "2"));
    let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
    assert!(!labels.contains(&"A.m.f"), "{labels:?}");
    assert!(labels.contains(&"N.h"), "{labels:?}");
    let old = "impl<T> S<T> { fn go(&self) { fn inner() {} } }";
    let rows = altered(
        "a.rs",
        old,
        "impl<T> S<T> { fn go(&mut self) { fn inner(x: u8) {} } }",
    );
    let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["S.go"]);
    let grown = altered(
        "a.rs",
        "struct S { a: u8 }\nfn f() { 1 }",
        "struct S { a: u8, b: u8 }\nfn f() { 2 }",
    );
    assert_eq!(grown.len(), 1);
}
