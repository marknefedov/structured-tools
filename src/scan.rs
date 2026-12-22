//! Account for every same-spelled match next to a set of semantic references.
//!
//! A reference list alone leaves the reader wondering what the server missed,
//! so agents repeat the search as text. This pass walks the repository once
//! and sorts each whole-word match into a reference, another symbol, a comment
//! or string, or a gap with the reason the server could not see it. Results
//! are evidence for a reader. They never add or change an edit.
use crate::index::{Lang, parse};
use crate::lsp::{normalize, relative};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tree_sitter::{Node, Tree};

const BUDGET: Duration = Duration::from_secs(12);
const MAX_FILE: u64 = 32 << 20;
const LISTED: usize = 40;
const STRINGS: usize = 6;
const IN_STRING: &str = "named in a string";

/// Zero-based line and byte column of each reference, by path from the root.
pub type Known = HashMap<String, HashSet<(usize, usize)>>;

/// What a definition request said about one match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Other,
    Same,
    /// A type stub that stands for the target's module.
    Stub,
    Nothing,
}

/// A match that text and build settings alone cannot settle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub path: String,
    pub line: usize,
    /// Zero-based byte column.
    pub column: usize,
    pub text: String,
    pub why: String,
    /// Ask the server for a definition before reporting this as a gap.
    pub probe: bool,
    /// The class that a string such as "module.Class.name" puts before the name.
    pub owner: Option<String>,
}

#[derive(Default, Debug)]
pub struct Audit {
    matches: usize,
    references: usize,
    /// Other symbols, comments and strings.
    other: usize,
    /// In another module or project with its own configuration.
    other_projects: usize,
    /// In code for another platform that never imports the target's package.
    other_builds: usize,
    unverified: usize,
    partial: bool,
    pub sites: Vec<Site>,
    /// Strings that hold exactly this name.
    strings: Vec<Site>,
}

impl Audit {
    fn merge(&mut self, next: Self) {
        self.matches += next.matches;
        self.references += next.references;
        self.other += next.other;
        self.other_projects += next.other_projects;
        self.other_builds += next.other_builds;
        self.partial |= next.partial;
        self.sites.extend(next.sites);
        self.strings.extend(next.strings);
    }

    /// Apply the server's answers in site order. None means not asked in time.
    pub fn settle(&mut self, answers: Vec<Option<Answer>>) {
        let mut answers = answers.into_iter();
        let mut sites = std::mem::take(&mut self.sites);
        sites.retain_mut(|site| {
            if !std::mem::take(&mut site.probe) {
                return true;
            }
            match answers.next().flatten() {
                Some(Answer::Other) => {
                    self.other += 1;
                    false
                }
                Some(Answer::Same) => {
                    site.why = "missing from references but resolves to this symbol".into();
                    true
                }
                Some(Answer::Stub) => {
                    site.why = "resolves to a type stub of this module".into();
                    true
                }
                Some(Answer::Nothing) => true,
                None => {
                    self.unverified += 1;
                    false
                }
            }
        });
        self.sites = sites;
    }

    /// Drop strings that name another class with a member of its own.
    pub fn discard(&mut self, separate: impl Fn(&str) -> bool) {
        let mut seen = HashMap::<String, bool>::new();
        let before = self.sites.len();
        self.sites.retain(|site| {
            let Some(owner) = &site.owner else {
                return true;
            };
            !*seen.entry(owner.clone()).or_insert_with(|| separate(owner))
        });
        self.other += before - self.sites.len();
    }

    /// How many places are left to check by hand, counting an unfinished
    /// search as one.
    pub fn open(&self) -> usize {
        self.sites.len() + self.unverified + usize::from(self.partial)
    }

    /// Say what was found and whether anything is left to check by hand.
    pub fn report(&self, name: &str, show: impl Fn(&str) -> String) -> Vec<String> {
        let mut parts = vec![];
        for (count, what) in [
            (self.other, "other symbols, comments or strings"),
            (self.other_projects, "in separate modules or projects"),
            (
                self.other_builds,
                "in code for other platforms that never imports it",
            ),
            (self.unverified, "not checked"),
        ] {
            if count > 0 {
                parts.push(format!("{count} {what}"));
            }
        }
        let rest = if parts.is_empty() {
            format!("no other matches of \"{name}\"")
        } else {
            format!("other matches of \"{name}\": {}", parts.join(", "))
        };
        if self.sites.is_empty() && !self.partial {
            return vec![format!("{rest}. Nothing left to check by hand")];
        }
        let mut out = vec![format!("{rest}. {} to check by hand", self.sites.len())];
        for s in self.sites.iter().take(LISTED) {
            out.push(format!(
                "  ? {}:{} [{}] {}",
                show(&s.path),
                s.line,
                s.why,
                s.text
            ));
        }
        if self.sites.len() > LISTED {
            out.push(format!("  ? {} more", self.sites.len() - LISTED));
        }
        if self.partial {
            out.push("  some files were too large or not reached in time".into());
        }
        out
    }
}

// Prefer Git's view so ignored build output stays out and directories with
// conventional names such as build/ stay in. Dependencies cannot refer back
// to the project, except through a link that resolves to a listed file.
pub fn files(root: &Path, patterns: &[String]) -> (Vec<String>, bool) {
    let keep = |path: &str| {
        !path
            .split('/')
            .any(|p| matches!(p, "node_modules" | "vendor"))
    };
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "-co", "--exclude-standard", "--"])
        // A leading star also matches directories, so names match at any depth.
        .args(
            patterns
                .iter()
                .map(|p| format!("*{}", p.trim_start_matches('*'))),
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // A directory inside another repository may be ignored there.
    if root.join(".git").exists()
        && let Ok(out) = cmd.output()
        && out.status.success()
    {
        let mut list: Vec<String> = out
            .stdout
            .split(|b| *b == 0)
            .filter_map(|p| std::str::from_utf8(p).ok())
            .filter(|p| !p.is_empty() && keep(p))
            .map(str::to_owned)
            .collect();
        // Unmerged entries repeat a path once per stage.
        list.sort_unstable();
        list.dedup();
        return (list, false);
    }
    let (mut list, mut partial, mut dirs) = (vec![], false, vec![root.to_owned()]);
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            partial = true;
            continue;
        };
        for entry in entries.flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let (Ok(kind), Some(name)) = (entry.file_type(), name.to_str()) else {
                continue;
            };
            if kind.is_dir() {
                if !name.starts_with('.') && !matches!(name, "target" | "node_modules" | "vendor") {
                    dirs.push(path);
                }
            } else if kind.is_file()
                && patterns.iter().any(|p| crate::index::glob(p, name))
                && let Some(rel) = relative(root, &path)
            {
                list.push(rel);
            }
        }
    }
    list.sort_unstable();
    (list, partial)
}

/// The last part of the name a Python file is imported by.
pub fn module(path: &str) -> &str {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    let stem = stem.strip_suffix("/__init__").unwrap_or(stem);
    stem.rsplit(['/', '\\']).next().unwrap_or(stem)
}

pub fn audit(
    root: &Path,
    path: &str,
    label: &str,
    line: Option<usize>,
    known: &Known,
    accepts: impl Fn(&str) -> bool + Sync,
) -> Option<Audit> {
    let lang = Lang::of(Path::new(path))?;
    let (owner, name) = label.rsplit_once('.').unwrap_or(("", label));
    let owner = owner.rsplit('.').next().unwrap_or_default();
    let name = name.trim_start_matches("r#").trim_start_matches(['#', '@']);
    // In Go and Rust a member of a type is always used through a value or path.
    let member = matches!(lang, Lang::Go | Lang::Rust)
        && (lang == Lang::Go || owner.starts_with(char::is_uppercase))
        && !owner.is_empty();
    if name.is_empty() || !name.chars().all(|c| lang.word(c)) {
        return None;
    }
    // Rust cannot name a method without calling it, or call a field directly.
    let called = line.filter(|_| lang == Lang::Rust && member).map(|line| {
        let text = fs::read_to_string(root.join(path)).unwrap_or_default();
        let text = text.lines().nth(line).unwrap_or_default();
        text.contains(&format!("fn {name}"))
    });
    let name = Name {
        text: name,
        member,
        called,
        // Members are never imported by name.
        module: if label.contains('.') {
            ""
        } else {
            module(path)
        },
    };
    let patterns: Vec<_> = lang.patterns().collect();
    let (list, partial) = files(root, &patterns);
    let build = Build::new(root, path, lang, known);
    let empty = HashSet::new();
    let (parts, late) = each(
        root,
        &list,
        name.text,
        accepts,
        |part: &mut Audit, rel, text| {
            let refs = known.get(rel).unwrap_or(&empty);
            inspect(part, &build, rel, text, &name, refs);
        },
    );
    let mut audit = Audit {
        partial: partial || late,
        ..Audit::default()
    };
    parts.into_iter().for_each(|part| audit.merge(part));
    // Code can look a member up by its name. A few such strings are worth
    // a look, and a common word has too many to mean anything.
    if audit.strings.len() <= STRINGS {
        audit.other -= audit.strings.len();
        audit.sites.append(&mut audit.strings);
    }
    audit.sites.sort();
    Some(audit)
}

// Visit every listed file that contains the text, on all cores. The flag
// reports files that were too large, unreadable or left when time ran out.
fn each<T: Default + Send>(
    root: &Path,
    list: &[String],
    needle: &str,
    accepts: impl Fn(&str) -> bool + Sync,
    visit: impl Fn(&mut T, &str, &str) + Sync,
) -> (Vec<T>, bool) {
    let deadline = Instant::now() + BUDGET;
    let (next, skipped) = (AtomicUsize::new(0), AtomicBool::new(false));
    let parts = Mutex::new(vec![]);
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    let skip = || skipped.store(true, Ordering::Relaxed);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut part = T::default();
                while let Some(rel) = list.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if Instant::now() >= deadline {
                        skip();
                        break;
                    }
                    if !accepts(rel) {
                        continue;
                    }
                    let file = root.join(rel);
                    // Links are covered by their target when it is tracked.
                    let Some(meta) = file.symlink_metadata().ok().filter(|m| m.is_file()) else {
                        continue;
                    };
                    let Ok(bytes) = (if meta.len() > MAX_FILE {
                        Err(std::io::ErrorKind::FileTooLarge.into())
                    } else {
                        fs::read(&file)
                    }) else {
                        skip();
                        continue;
                    };
                    let text = String::from_utf8_lossy(&bytes);
                    if text.contains(needle) {
                        visit(&mut part, rel, &text);
                    }
                }
                parts.lock().unwrap().push(part);
            });
        }
    });
    (parts.into_inner().unwrap(), skipped.into_inner())
}

/// Search the source files of every supported language.
pub fn search<T: Default + Send>(
    root: &Path,
    needle: &str,
    accepts: impl Fn(&str) -> bool + Sync,
    visit: impl Fn(&mut T, &str, &str) + Sync,
) -> (Vec<T>, bool) {
    let patterns: Vec<_> = Lang::ALL.into_iter().flat_map(Lang::patterns).collect();
    let (mut list, partial) = files(root, &patterns);
    // Like rg, leave hidden directories out. They hold tools and copies of
    // other projects.
    list.retain(|path| !path.starts_with('.') && !path.contains("/."));
    let (parts, late) = each(root, &list, needle, accepts, visit);
    (parts, partial || late)
}

struct Name<'a> {
    text: &'a str,
    /// Always used through a value or a path.
    member: bool,
    /// For Rust members, whether it is a method.
    called: Option<bool>,
    /// What an import of the target's file calls it.
    module: &'a str,
}

fn inspect(
    out: &mut Audit,
    build: &Build,
    rel: &str,
    text: &str,
    name: &Name<'_>,
    refs: &HashSet<(usize, usize)>,
) {
    let Name {
        text: name,
        member,
        called,
        module,
    } = *name;
    let word = |c: char| build.lang.word(c);
    let mut starts = BTreeMap::<usize, Vec<usize>>::new();
    for &(line, col) in refs {
        starts.entry(line).or_default().push(col);
    }
    let mut rest = vec![];
    let mut offset = 0;
    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let at = offset;
        offset += raw.len();
        if !raw.contains(name) {
            continue;
        }
        let line = raw.trim_end_matches(['\n', '\r']);
        let cols = starts.get(&n).map_or(&[][..], Vec::as_slice);
        for (i, _) in line.match_indices(name) {
            if line[..i].ends_with(word) || line[i + name.len()..].starts_with(word) {
                continue;
            }
            out.matches += 1;
            // A server range may include a sigil, as in r#type or #field.
            let reference = cols.iter().any(|&c| {
                c <= i
                    && line
                        .get(c..i)
                        .is_some_and(|s| matches!(s, "" | "#" | "r#" | "@"))
            });
            if reference {
                out.references += 1;
            } else {
                rest.push((at + i, n + 1, i, line));
            }
        }
    }
    if rest.is_empty() {
        return;
    }
    let gap = build.gap(rel, text);
    if gap == Gap::Elsewhere {
        out.other_projects += rest.len();
        return;
    }
    // The server type-checked this file, so what it left out is something
    // else. Parse only where it can be blind.
    let blind = match build.lang {
        Lang::Go => false,
        Lang::Rust => text.contains("macro_rules!") || text.contains("cfg("),
        Lang::Python => true,
        Lang::Script => [" any)", "} as any", "} as unknown", "<any>{"]
            .iter()
            .any(|cast| text.contains(cast)),
    };
    let quoted = |i: usize, line: &str| {
        line[..i].ends_with(['"', '\'', '`', '.'])
            && line[i + name.len()..].starts_with(['"', '\'', '`'])
    };
    if gap == Gap::None && !blind && !rest.iter().any(|(_, _, i, line)| quoted(*i, line)) {
        out.other += rest.len();
        return;
    }
    if build.lang == Lang::Python {
        // Plain names resolve statically, but sometimes to a stub of the
        // target's module. Members and dynamic access may not resolve.
        let imported = text.lines().any(|line| {
            let line = line.trim_start();
            (line.starts_with("import ") || line.starts_with("from "))
                && line.split(|c| !word(c)).any(|w| w == module)
        });
        rest.retain(|(_, _, i, line)| {
            let open = line[..*i].ends_with('.') || quoted(*i, line) || imported;
            out.other += usize::from(!open);
            open
        });
        if rest.is_empty() {
            return;
        }
    }
    if matches!(build.lang, Lang::Go | Lang::Rust) {
        rest.retain(|(_, _, i, line)| {
            let before = line[..*i].trim_end();
            let declares = ["fn", "func", "let", "struct", "enum", "type", "mod", "$"];
            let open = if quoted(*i, line) {
                true
            } else if member {
                let after = line[*i + name.len()..].trim_start();
                let call = after.starts_with('(') || after.starts_with("::<");
                // The rest of the path names something inside a module or type.
                let module = after.starts_with("::") && !call;
                before.ends_with("::") && !module
                    || before.ends_with('.') && called.is_none_or(|called| called == call)
            } else {
                !declares.iter().any(|k| before.ends_with(k))
            };
            out.other += usize::from(!open);
            open
        });
        if rest.is_empty() {
            return;
        }
    }
    let tree = parse(Path::new(rel), text);
    for (byte, line, column, content) in rest {
        let syntax = tree.as_ref().map_or(Syntax::Other, |tree| {
            classify(build.lang, tree, text, byte, byte + name.len())
        });
        let site = |why: String, probe, owner| Site {
            owner,
            path: rel.to_owned(),
            line,
            column,
            text: content.trim().chars().take(100).collect(),
            why,
            probe,
        };
        let (why, probe) = match (syntax, &gap) {
            (Syntax::Text, _) if quoted(column, content) => {
                out.other += 1;
                // One more than the limit is enough to know there are many.
                if out.strings.len() <= STRINGS {
                    out.strings.push(site(IN_STRING.into(), false, None));
                }
                continue;
            }
            (Syntax::Text, _) | (Syntax::Other, Gap::None | Gap::Elsewhere) => {
                out.other += 1;
                continue;
            }
            (Syntax::Gap(why, probe), _) => (why, probe),
            (Syntax::Other, Gap::Unrelated) => {
                out.other_builds += 1;
                continue;
            }
            (Syntax::Other, Gap::Hidden(why, probe)) => (why.clone(), *probe),
        };
        let owner = (why == IN_STRING)
            .then(|| content[..column].strip_suffix('.'))
            .flatten()
            .and_then(|before| before.rsplit(|c| !word(c)).next())
            .filter(|owner| owner.starts_with(char::is_uppercase))
            .map(str::to_owned);
        out.sites.push(site(why, probe, owner));
    }
}

#[derive(Debug, PartialEq)]
enum Syntax {
    /// A comment or a string.
    Text,
    Other,
    Gap(String, bool),
}

fn classify(lang: Lang, tree: &Tree, text: &str, start: usize, end: usize) -> Syntax {
    let Some(leaf) = tree.root_node().descendant_for_byte_range(start, end) else {
        return Syntax::Other;
    };
    let mut node = Some(leaf);
    let mut quoted = true;
    while let Some(n) = node {
        let kind = n.kind();
        if kind.contains("comment") {
            return Syntax::Text;
        }
        // Code can appear again inside a template or an f-string.
        quoted &= !matches!(kind, "template_substitution" | "interpolation");
        if quoted && (kind.contains("string") || kind == "char_literal" || kind == "regex") {
            return if lang == Lang::Python && dynamic(n, text) {
                Syntax::Gap(IN_STRING.into(), false)
            } else {
                Syntax::Text
            };
        }
        if lang == Lang::Rust {
            match kind {
                "macro_definition" => {
                    return Syntax::Gap("macro_rules body, not expanded by name".into(), false);
                }
                // Paths in derives, lints and cfg predicates.
                "attribute_item" | "inner_attribute_item" => return Syntax::Other,
                _ => {}
            }
            if let Some(why) = gate(n, text) {
                return Syntax::Gap(why, true);
            }
        }
        node = n.parent();
    }
    let member = leaf
        .parent()
        .filter(|p| matches!(p.kind(), "attribute" | "member_expression"));
    match (lang, member) {
        (Lang::Python, Some(p))
            if p.child_by_field_name("attribute")
                .is_some_and(|a| a.id() == leaf.id()) =>
        {
            Syntax::Gap("receiver type unknown".into(), true)
        }
        (Lang::Python, None) if leaf.kind() == "identifier" => {
            Syntax::Gap("not resolved to this module".into(), true)
        }
        (Lang::Script, Some(p))
            if p.child_by_field_name("object").is_some_and(|o| {
                text[o.byte_range()]
                    .trim_end_matches('!')
                    .ends_with(" any)")
            }) =>
        {
            Syntax::Gap("receiver cast to any".into(), false)
        }
        (Lang::Script, _) if stand_in(leaf, text) => {
            Syntax::Gap("member of an object cast to any".into(), false)
        }
        _ => Syntax::Other,
    }
}

// Tests replace an object with `{ name: () => {} } as any`. The type checker
// does not connect its members to the real type, but the program does.
fn stand_in(leaf: Node<'_>, text: &str) -> bool {
    let key = leaf.parent().filter(|p| {
        ["key", "name"].iter().any(|field| {
            p.child_by_field_name(field)
                .is_some_and(|k| k.id() == leaf.id())
        }) && matches!(p.kind(), "pair" | "method_definition")
    });
    let shorthand = leaf.kind() == "shorthand_property_identifier";
    let mut node = key.or_else(|| shorthand.then_some(leaf));
    while let Some(n) = node.and_then(|n| n.parent()) {
        match n.kind() {
            "object" | "pair" | "array" | "parenthesized_expression" => {}
            "as_expression" | "type_assertion" => {
                let part = &text[n.byte_range()];
                return part.ends_with(" any")
                    || part.ends_with(" unknown")
                    || part.starts_with("<any>");
            }
            _ => return false,
        }
        node = Some(n);
    }
    false
}

// getattr(obj, "name") and mock.patch("module.name") use the name at run time.
fn dynamic(mut node: Node<'_>, text: &str) -> bool {
    for _ in 0..3 {
        let Some(parent) = node.parent() else {
            return false;
        };
        if parent.kind() == "call"
            && let Some(f) = parent.child_by_field_name("function")
        {
            let name = &text[f.byte_range()];
            let last = name.rsplit('.').next().unwrap_or_default();
            return matches!(name, "getattr" | "setattr" | "hasattr" | "delattr")
                || matches!(last, "patch" | "attrgetter" | "methodcaller")
                || name.ends_with("patch.object");
        }
        node = parent;
    }
    false
}

// Attributes precede the item, field, arm or statement they apply to.
fn gate(node: Node<'_>, text: &str) -> Option<String> {
    let mut prev = node.prev_named_sibling();
    while let Some(n) = prev {
        match n.kind() {
            "attribute_item" | "inner_attribute_item" => {
                if let Some(why) = cfg_gap(&text[n.byte_range()]) {
                    return Some(why);
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = n.prev_named_sibling();
    }
    None
}

fn cfg_gap(attribute: &str) -> Option<String> {
    let body = attribute.trim_start_matches(['#', '!', '[', ' ']);
    let body = body.strip_prefix("cfg")?.trim_start().strip_prefix('(')?;
    let body = &body[..body.rfind(')')?];
    let mut rest = body;
    (cfg(&mut rest) != Some(true)).then(|| {
        let text: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("cfg({})", text.chars().take(60).collect::<String>())
    })
}

// Some(value) for predicates known on this host. Features stay unknown
// because workspace unification can enable them.
fn cfg(input: &mut &str) -> Option<bool> {
    let s = input.trim_start();
    let end = s
        .find(|c: char| c != '_' && !c.is_alphanumeric())
        .unwrap_or(s.len());
    let (name, tail) = s.split_at(end);
    let tail = tail.trim_start();
    if let Some(mut args) = tail.strip_prefix('(') {
        let mut values = vec![];
        loop {
            args = args.trim_start();
            if let Some(rest) = args.strip_prefix(')') {
                *input = rest;
                break;
            }
            if args.is_empty() {
                *input = args;
                return None;
            }
            let before = args.len();
            values.push(cfg(&mut args));
            args = args.trim_start().trim_start_matches(',');
            if args.len() == before {
                *input = "";
                return None;
            }
        }
        return match name {
            "all" if values.contains(&Some(false)) => Some(false),
            "all" => values.iter().all(|v| *v == Some(true)).then_some(true),
            "any" if values.contains(&Some(true)) => Some(true),
            "any" => values.iter().all(|v| *v == Some(false)).then_some(false),
            "not" => values.first().copied().flatten().map(|v| !v),
            _ => None,
        };
    }
    if let Some(value) = tail.strip_prefix('=') {
        let value = value.trim_start().strip_prefix('"')?;
        let (value, rest) = value.split_once('"')?;
        *input = rest;
        return match name {
            "target_os" => Some(value == std::env::consts::OS),
            "target_arch" => Some(value == std::env::consts::ARCH),
            "target_family" => Some(value == std::env::consts::FAMILY),
            _ => None,
        };
    }
    *input = tail;
    match name {
        "test" | "debug_assertions" | "rust_analyzer" => Some(true),
        "unix" => Some(cfg!(unix)),
        "windows" => Some(cfg!(windows)),
        _ => Some(false),
    }
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

#[derive(Clone, Debug, PartialEq)]
enum Gap {
    None,
    /// Built for another platform and not importing the target.
    Unrelated,
    /// Another project with its own configuration.
    Elsewhere,
    Hidden(String, bool),
}

/// Which files the language server had in its build, decided from the same
/// inputs it uses. Anything uncertain is left for the server to answer.
struct Build<'a> {
    root: &'a Path,
    lang: Lang,
    tags: HashSet<String>,
    module: Option<PathBuf>,
    modules: HashSet<PathBuf>,
    project: Option<Project>,
    cache: Mutex<HashMap<PathBuf, Option<PathBuf>>>,
    gates: Mutex<HashMap<PathBuf, Option<String>>>,
    /// Directories that hold the target or use it.
    near: HashSet<String>,
    /// The quoted import path of the target's Go package.
    import: Option<String>,
}

impl<'a> Build<'a> {
    fn new(root: &'a Path, source: &str, lang: Lang, known: &Known) -> Self {
        let mut build = Self {
            root,
            lang,
            tags: HashSet::new(),
            module: None,
            modules: HashSet::new(),
            project: None,
            cache: Mutex::default(),
            gates: Mutex::default(),
            near: known.keys().map(|p| folder(p).to_owned()).collect(),
            import: None,
        };
        build.near.insert(folder(source).to_owned());
        let source = root.join(source);
        match lang {
            Lang::Go => {
                build.module = build.nearest(&source, &["go.mod"]);
                build.tags = go_tags(std::env::var("GOFLAGS").ok().as_deref());
                if let Some(module) = &build.module {
                    let text = fs::read_to_string(module.join("go.mod")).unwrap_or_default();
                    let name = text.lines().find_map(|l| l.trim().strip_prefix("module "));
                    let dir = source.parent().and_then(|d| relative(module, d));
                    if let (Some(name), Some(dir)) = (name, dir) {
                        let name = name.trim().trim_matches('"');
                        build.import = Some(format!(
                            "\"{}\"",
                            format!("{name}/{dir}").trim_end_matches('/')
                        ));
                    }
                    for dir in module.ancestors().take_while(|d| d.starts_with(root)) {
                        if let Ok(text) = fs::read_to_string(dir.join("go.work")) {
                            build.modules = go_work(dir, &text);
                            break;
                        }
                    }
                }
            }
            Lang::Script => {
                build.module = build.nearest(&source, CONFIGS);
                build.project = build.module.as_deref().and_then(Project::load);
            }
            _ => {}
        }
        build
    }

    fn nearest(&self, file: &Path, markers: &[&str]) -> Option<PathBuf> {
        let dir = file.parent()?;
        if let Some(hit) = self.cache.lock().unwrap().get(dir) {
            return hit.clone();
        }
        let hit = dir
            .ancestors()
            .take_while(|d| d.starts_with(self.root))
            .find(|d| markers.iter().any(|m| d.join(m).is_file()))
            .map(Path::to_owned);
        self.cache
            .lock()
            .unwrap()
            .insert(dir.to_owned(), hit.clone());
        hit
    }

    fn gap(&self, rel: &str, text: &str) -> Gap {
        let file = self.root.join(rel);
        match self.lang {
            Lang::Go => {
                if let Some(why) = go_excluded(rel, text, &self.tags) {
                    let uses = self.near.contains(folder(rel))
                        || self
                            .import
                            .as_ref()
                            .is_none_or(|i| text.contains(i.as_str()));
                    return if uses {
                        Gap::Hidden(why, false)
                    } else {
                        Gap::Unrelated
                    };
                }
                let module = self.nearest(&file, &["go.mod"]);
                let shared = module == self.module
                    || module.as_ref().is_some_and(|m| self.modules.contains(m))
                        && self
                            .module
                            .as_ref()
                            .is_some_and(|m| self.modules.contains(m));
                if shared { Gap::None } else { Gap::Elsewhere }
            }
            Lang::Script => {
                if self.nearest(&file, CONFIGS) != self.module {
                    return Gap::Elsewhere;
                }
                match &self.project {
                    Some(p) if !p.includes(&file) => {
                        Gap::Hidden("not matched by tsconfig include".into(), true)
                    }
                    _ => Gap::None,
                }
            }
            Lang::Rust => match self.module_gate(&file) {
                Some(why) => Gap::Hidden(why, true),
                None => Gap::None,
            },
            Lang::Python => Gap::None,
        }
    }

    // #[cfg(windows)] mod imp; hides a whole file and everything below it.
    fn module_gate(&self, file: &Path) -> Option<String> {
        if let Some(hit) = self.gates.lock().unwrap().get(file) {
            return hit.clone();
        }
        let mut child = file.to_owned();
        if file.file_name().is_some_and(|n| n == "mod.rs") {
            child.pop();
        }
        let mut found = None;
        while found.is_none()
            && let Some(dir) = child.parent().filter(|p| p.starts_with(self.root))
        {
            if dir.join("Cargo.toml").is_file() {
                break;
            }
            let Some(stem) = child.file_stem().and_then(|s| s.to_str()) else {
                break;
            };
            let declaration = format!("mod {stem};");
            let parents = ["lib.rs", "main.rs", "mod.rs"].map(|s| dir.join(s));
            for parent in parents.into_iter().chain([dir.with_extension("rs")]) {
                if parent == file {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&parent) else {
                    continue;
                };
                for (i, _) in text.match_indices(&declaration) {
                    let mut lines = text[..i].lines().rev();
                    // The declaration's own line can start with pub or pub(crate).
                    let own = text[..i].rsplit('\n').next().unwrap_or_default().trim();
                    if !own.is_empty() {
                        lines.next();
                    }
                    found = lines
                        .map(str::trim)
                        .take_while(|l| l.starts_with("#[") || l.starts_with("//"))
                        .find_map(cfg_gap);
                    if found.is_some() {
                        break;
                    }
                }
            }
            child.pop();
        }
        self.gates
            .lock()
            .unwrap()
            .insert(file.to_owned(), found.clone());
        found
    }
}

const GOOS: &str = "aix android darwin dragonfly freebsd hurd illumos ios js linux nacl netbsd openbsd plan9 solaris wasip1 windows zos";
const GOARCH: &str = "386 amd64 amd64p32 arm arm64 arm64be armbe loong64 mips mips64 mips64le mips64p32 mips64p32le mipsle ppc ppc64 ppc64le riscv riscv64 s390 s390x sparc sparc64 wasm";

fn go_tags(flags: Option<&str>) -> HashSet<String> {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let os = env("GOOS").unwrap_or_else(|| {
        match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        }
        .into()
    });
    let arch = env("GOARCH").unwrap_or_else(|| {
        match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            "x86" => "386",
            other => other,
        }
        .into()
    });
    let mut tags = HashSet::from(["gc".to_owned(), "cgo".to_owned()]);
    if !matches!(os.as_str(), "windows" | "plan9" | "js" | "wasip1") {
        tags.insert("unix".into());
    }
    tags.extend([os, arch]);
    for flag in flags.unwrap_or_default().split_whitespace() {
        if let Some(list) = flag.trim_start_matches('-').strip_prefix("tags=") {
            tags.extend(list.split(',').map(str::to_owned));
        }
    }
    tags
}

fn go_excluded(rel: &str, text: &str, tags: &HashSet<String>) -> Option<String> {
    let mut parts: Vec<_> = rel.split('/').collect();
    let file = parts.pop()?;
    if let Some(dir) = parts
        .iter()
        .find(|d| **d == "testdata" || d.starts_with(['_', '.']))
    {
        return Some(format!("{dir}/ is not built"));
    }
    if file.starts_with(['_', '.']) {
        return Some("ignored file name".into());
    }
    let stem = file.strip_suffix(".go").unwrap_or(file);
    let stem = stem.strip_suffix("_test").unwrap_or(stem);
    // A bare linux.go carries no constraint. The first word never counts.
    let words: Vec<_> = stem.split('_').skip(1).collect();
    let is = |list: &str, w: &str| list.split(' ').any(|k| k == w);
    let mut suffix = vec![];
    if let Some(last) = words.last() {
        if is(GOARCH, last) {
            suffix.push(*last);
            suffix.extend(words.iter().rev().nth(1).filter(|w| is(GOOS, w)));
        } else if is(GOOS, last) {
            suffix.push(*last);
        }
    }
    if let Some(tag) = suffix.into_iter().find(|t| !tags.contains(*t)) {
        return Some(format!("built only for {tag}"));
    }
    for line in text.lines().map(str::trim) {
        if let Some(expr) = line.strip_prefix("//go:build ") {
            return (!go_expr(expr, tags)).then(|| format!("//go:build {expr}"));
        }
        if line.starts_with("package ") {
            break;
        }
    }
    None
}

fn go_expr(expr: &str, tags: &HashSet<String>) -> bool {
    fn any(s: &mut &str, t: &HashSet<String>) -> bool {
        let mut value = all(s, t);
        while let Some(rest) = s.trim_start().strip_prefix("||") {
            *s = rest;
            value |= all(s, t);
        }
        value
    }
    fn all(s: &mut &str, t: &HashSet<String>) -> bool {
        let mut value = unary(s, t);
        while let Some(rest) = s.trim_start().strip_prefix("&&") {
            *s = rest;
            value &= unary(s, t);
        }
        value
    }
    fn unary(s: &mut &str, t: &HashSet<String>) -> bool {
        let text = s.trim_start();
        if let Some(rest) = text.strip_prefix('!') {
            *s = rest;
            return !unary(s, t);
        }
        if let Some(rest) = text.strip_prefix('(') {
            *s = rest;
            let value = any(s, t);
            *s = s.trim_start().trim_start_matches(')');
            return value;
        }
        let end = text
            .find(|c: char| !(c == '_' || c == '.' || c.is_alphanumeric()))
            .unwrap_or(text.len());
        let (tag, rest) = text.split_at(end);
        *s = rest;
        t.contains(tag) || tag.starts_with("go1")
    }
    any(&mut &expr[..], tags)
}

fn go_work(dir: &Path, text: &str) -> HashSet<PathBuf> {
    let mut block = false;
    let mut uses = HashSet::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or_default().trim();
        let entry = if block {
            if line == ")" {
                block = false;
                continue;
            }
            line
        } else if let Some(rest) = line.strip_prefix("use") {
            let rest = rest.trim();
            if rest == "(" {
                block = true;
                continue;
            }
            rest
        } else {
            continue;
        };
        let entry = entry.trim_matches(['"', '`']);
        if !entry.is_empty() {
            uses.insert(normalize(&dir.join(entry)));
        }
    }
    uses
}

const CONFIGS: &[&str] = &["tsconfig.json", "jsconfig.json"];

#[derive(Debug)]
struct Project {
    dir: PathBuf,
    include: Vec<String>,
    exclude: Vec<String>,
    files: Vec<PathBuf>,
}

impl Project {
    // Each list is inherited as a whole and stays relative to the file that
    // declares it. Give up on package-based extends and treat all as included.
    fn load(dir: &Path) -> Option<Self> {
        let mut path = CONFIGS.iter().map(|c| dir.join(c)).find(|p| p.is_file())?;
        let mut out = Self {
            dir: dir.to_owned(),
            include: vec![],
            exclude: vec![],
            files: vec![],
        };
        let (mut listed, mut excluded) = (false, false);
        for _ in 0..8 {
            let data: Value = serde_json::from_str(&strip_json(&fs::read_to_string(&path).ok()?))
                .ok()
                .filter(Value::is_object)?;
            let base = path.parent()?.to_owned();
            let strings = |key: &str| {
                let rows = data[key].as_array()?;
                Some(
                    rows.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                )
            };
            let resolve = |list: Vec<String>| {
                list.into_iter()
                    .filter_map(|p| {
                        let abs = normalize(&base.join(p));
                        abs.to_str().map(|s| s.replace('\\', "/"))
                    })
                    .collect::<Vec<_>>()
            };
            if !listed && (data.get("include").is_some() || data.get("files").is_some()) {
                listed = true;
                out.include = resolve(strings("include").unwrap_or_default());
                out.files = resolve(strings("files").unwrap_or_default())
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
            }
            if !excluded && let Some(list) = strings("exclude") {
                excluded = true;
                out.exclude = resolve(list);
            }
            if listed && excluded {
                break;
            }
            let Some(parent) = data["extends"].as_str() else {
                break;
            };
            if !parent.starts_with('.') {
                return None;
            }
            let mut next = base.join(parent);
            if next.extension().is_none_or(|e| e != "json") {
                next = PathBuf::from(format!("{}.json", next.display()));
            }
            path = next;
        }
        if !listed {
            out.include = vec![format!("{}/**/*", dir.to_str()?.replace('\\', "/"))];
        }
        Some(out)
    }

    fn includes(&self, file: &Path) -> bool {
        if self.files.iter().any(|f| f == file) {
            return true;
        }
        let Some(path) = file.to_str().map(|s| s.replace('\\', "/")) else {
            return true;
        };
        debug_assert!(file.starts_with(&self.dir));
        let hit = |p: &String| glob(p, &path) || glob(&format!("{p}/**/*"), &path);
        self.include.iter().any(hit) && !self.exclude.iter().any(hit)
    }
}

// * and ? stay within one segment and ** matches any number of segments.
fn glob(pattern: &str, path: &str) -> bool {
    fn segment(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => segment(&p[1..], s) || !s.is_empty() && segment(p, &s[1..]),
            (Some(b'?'), Some(_)) => segment(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => segment(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn walk(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => walk(&p[1..], s) || !s.is_empty() && walk(p, &s[1..]),
            (Some(a), Some(b)) => segment(a.as_bytes(), b.as_bytes()) && walk(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let split = |s| str::split(s, '/').collect::<Vec<_>>();
    walk(&split(pattern), &split(path))
}

// tsconfig files allow comments and trailing commas.
fn strip_json(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                quoted = false;
            }
        } else if c == '"' {
            quoted = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    out.push(c);
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut last = ' ';
            for c in chars.by_ref() {
                if last == '*' && c == '/' {
                    break;
                }
                last = c;
            }
        } else {
            if matches!(c, ']' | '}') {
                let end = out.trim_end().len();
                if out[..end].ends_with(',') {
                    out.truncate(end - 1);
                }
            }
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("st-audit-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }
    fn put(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }
    fn run(root: &Path, path: &str, name: &str, refs: &[(&str, usize, usize)]) -> Audit {
        let mut known = Known::new();
        let line = refs.first().map(|r| r.1);
        for (file, line, col) in refs {
            known
                .entry((*file).into())
                .or_default()
                .insert((*line, *col));
        }
        audit(root, path, name, line, &known, |_| true).unwrap()
    }
    fn why(audit: &Audit) -> Vec<(String, usize, bool)> {
        let row = |s: &Site| (format!("{} {}", s.path, s.why), s.line, s.probe);
        audit.sites.iter().map(row).collect()
    }

    #[test]
    fn go_build_settings_explain_missing_uses() {
        let root = dir("go");
        put(
            &root,
            &[
                ("go.mod", "module x\n"),
                (
                    "a.go",
                    "package x\n\nfunc Run() {} // Run it\n\nvar s = \"Run\"\n",
                ),
                ("b.go", "package x\n\nvar _ = Run\nvar _ = other.Run\n"),
                ("c_plan9.go", "package x\n\nvar _ = Run\n"),
                (
                    "d.go",
                    "//go:build ignore || (plan9 && !cgo)\n\npackage x\n\nvar _ = Run\n",
                ),
                (
                    "e.go",
                    "//go:build !plan9 && go1.2\n\npackage x\n\nvar _ = y.Run\n",
                ),
                (
                    "testdata/f.go",
                    "package x\n\nimport \"x\"\nvar _ = x.Run\n",
                ),
                ("far/w_plan9.go", "package far\n\nvar _ = w.Run\n"),
                ("tools/go.mod", "module y\n"),
                ("tools/g.go", "package y\n\nvar _ = Run\n"),
                ("vendor/z/z.go", "package z\n\nvar _ = Run\n"),
            ],
        );
        let audit = run(&root, "a.go", "Run", &[("a.go", 2, 5), ("b.go", 2, 8)]);
        assert_eq!(
            why(&audit),
            [
                ("a.go named in a string".into(), 5, false),
                ("c_plan9.go built only for plan9".into(), 3, false),
                ("d.go //go:build ignore || (plan9 && !cgo)".into(), 5, false),
                ("testdata/f.go testdata/ is not built".into(), 4, false),
            ]
        );
        assert_eq!((audit.matches, audit.references, audit.other), (11, 2, 3));
        let report = audit.report("Run", |p| format!("./{p}"));
        assert_eq!(
            report[0],
            "other matches of \"Run\": 3 other symbols, comments or strings, 1 in separate modules or projects, 1 in code for other platforms that never imports it. 4 to check by hand"
        );
        assert_eq!(
            report[2],
            "  ? ./c_plan9.go:3 [built only for plan9] var _ = Run"
        );
        fs::write(root.join("go.work"), "go 1.24\nuse (\n\t.\n\t./tools\n)\n").unwrap();
        let audit = run(&root, "a.go", "Run", &[]);
        assert_eq!(audit.other_projects, 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_cfg_macros_and_modules() {
        let root = dir("rust");
        put(
            &root,
            &[
                ("Cargo.toml", "[package]"),
                (
                    "src/lib.rs",
                    "#[cfg(target_os = \"plan9\")]\nmod gone;\nmod kept;\nfn run() {}\nmacro_rules! m { () => { run() } }\nfn a() { run(); dbg!(run()); }\n#[cfg(feature = \"x\")]\nfn b() { run() }\n#[cfg(all(test, not(target_os = \"plan9\")))]\nfn c() { x.run() }\n",
                ),
                ("src/gone.rs", "fn d() { crate::run() }\n"),
                ("src/kept.rs", "fn e() { r#run(); y.run() }\n"),
            ],
        );
        let refs = [
            ("src/lib.rs", 3, 3),
            ("src/lib.rs", 5, 9),
            ("src/kept.rs", 0, 9),
        ];
        let mut audit = run(&root, "src/lib.rs", "run", &refs);
        assert_eq!(
            why(&audit),
            [
                ("src/gone.rs cfg(target_os = \"plan9\")".into(), 1, true),
                (
                    "src/lib.rs macro_rules body, not expanded by name".into(),
                    5,
                    false
                ),
                ("src/lib.rs cfg(feature = \"x\")".into(), 8, true),
            ]
        );
        assert_eq!((audit.references, audit.other), (3, 3));
        // The server resolved the first one and never got to the second.
        audit.settle(vec![Some(Answer::Same), None]);
        assert_eq!((audit.sites.len(), audit.unverified), (2, 1));
        assert!(audit.sites[0].why.contains("resolves to this symbol"));
        let done = Audit::default().report("run", str::to_owned);
        assert_eq!(
            done,
            ["no other matches of \"run\". Nothing left to check by hand"]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_methods_and_fields() {
        let root = dir("fields");
        let text = "struct A { size: u8 }\nimpl A { fn size(&self) -> u8 { self.size } }\n#[cfg(target_os = \"plan9\")]\nfn w(a: A) { a.size(); a.size; A::size; a.size::<u8>(); size::X }\n";
        put(&root, &[("Cargo.toml", ""), ("src/lib.rs", text)]);
        let method = run(&root, "src/lib.rs", "A.size", &[("src/lib.rs", 1, 12)]);
        assert_eq!(method.sites.len(), 3, "{:?}", method.sites);
        let field = [("src/lib.rs", 0, 11), ("src/lib.rs", 1, 36)];
        let field = run(&root, "src/lib.rs", "A.size", &field);
        assert_eq!(field.sites.len(), 2, "{:?}", field.sites);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cfg_predicates() {
        for (text, hidden) in [
            ("#[cfg(test)]", false),
            ("#[cfg(any(test, feature = \"a\"))]", false),
            ("#[cfg(all(test, feature = \"a\"))]", true),
            ("#[cfg(not(test))]", true),
            ("#![cfg(target_os = \"plan9\")]", true),
            ("#[cfg(not(any(target_os = \"plan9\", loom)))]", false),
            ("#[cfg_attr(test, derive(Debug))]", false),
            ("#[cfg(((]", false),
            ("#[inline]", false),
        ] {
            assert_eq!(cfg_gap(text).is_some(), hidden, "{text}");
        }
    }

    #[test]
    fn python_members_need_the_server() {
        let root = dir("python");
        put(
            &root,
            &[(
                "a.py",
                "def go(): pass\ngo()\nx.go()\ngetattr(x, 'go')\nprint(f'{go} go')\nf(go=1)\n# go\n",
            )],
        );
        let audit = run(&root, "a.py", "go", &[("a.py", 0, 4), ("a.py", 1, 0)]);
        assert_eq!(
            why(&audit),
            [
                ("a.py receiver type unknown".into(), 3, true),
                ("a.py named in a string".into(), 4, false),
            ]
        );
        assert_eq!(audit.other, 4, "{audit:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typescript_projects_and_includes() {
        let root = dir("script");
        put(
            &root,
            &[
                (
                    "app/tsconfig.json",
                    "{ // tests build separately\n \"extends\": \"../base.json\", \"exclude\": [\"**/*.test.ts\",], }",
                ),
                ("base.json", "{\"include\":[\"app/src\"]}"),
                (
                    "app/src/a.ts",
                    "class A { #go = 1; go() {} }\nlet s = `go ${a.go()}`;\n",
                ),
                ("app/src/a.test.ts", "a.go();\n"),
                ("app/other/b.ts", "$go; b.go();\n"),
                ("web/tsconfig.json", "{}"),
                ("web/c.ts", "c.go();\n"),
                (
                    "app/src/fake.ts",
                    "x = { a: { go: () => 1 } } as any;\ny = { go() {} } as unknown as A;\nz = { go: 1 } as B;\n",
                ),
            ],
        );
        let refs = [("app/src/a.ts", 0, 19), ("app/src/a.ts", 1, 16)];
        let audit = run(&root, "app/src/a.ts", "go", &refs);
        assert_eq!(
            why(&audit),
            [
                (
                    "app/other/b.ts not matched by tsconfig include".into(),
                    1,
                    true
                ),
                (
                    "app/src/a.test.ts not matched by tsconfig include".into(),
                    1,
                    true
                ),
                (
                    "app/src/fake.ts member of an object cast to any".into(),
                    1,
                    false
                ),
                (
                    "app/src/fake.ts member of an object cast to any".into(),
                    2,
                    false
                ),
            ]
        );
        assert_eq!((audit.references, audit.other), (2, 3));
        assert_eq!(audit.other_projects, 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn globs() {
        for (pattern, path, hit) in [
            ("/a/**/*", "/a/b/c.ts", true),
            ("/a/*", "/a/b/c.ts", false),
            ("/a/**/*.test.ts", "/a/x.test.ts", true),
            ("/a/?.ts", "/a/bc.ts", false),
        ] {
            assert_eq!(glob(pattern, path), hit, "{pattern} {path}");
        }
    }
}
