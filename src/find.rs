//! Finds the code behind a description in plain words. For each word it knows
//! where it appears: in a declaration's name, its comment, its signature or
//! its body. Rare words count for more. There is no stored index, so an answer
//! always matches the files as they are.
use crate::index::{Decl, Index};
use crate::query::{emit, finish};
use crate::scan::search;
use crate::show::{short, signature};
use crate::target::{Base, Scope, is_test};
use crate::{Options, Result};
use aho_corasick::AhoCorasick;
use std::io::{self, BufWriter};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const USAGE: &str = "st find WORDS... [-l] [--within DIR] [--no-tests]";
const TEXT: &str = "Rank declarations by how well their names, comments and code match a description, such as: st find retry upload after timeout. Lists the 40 best names by file, then prints the first in full, up to 180 lines, and the matching lines of the next.\n-l  one line for each instead: path:first-last and signature";
/// Files worth parsing.
const PARSED: usize = 60;
/// Lines in one block when judging a file before parsing it.
const BLOCK: usize = 40;
/// Declarations listed, with -l and without, and those printed with code.
const LIST: usize = 30;
const ROWS: usize = 40;
/// Names listed in the order of their score before the rest go by file.
const BEST: usize = 4;
const CODE: usize = 5;
const TESTS: usize = 5;
/// Lines of whole declarations to print, the most for one that is not the
/// best, and how close to the best it must score.
const TOTAL: usize = 180;
const SHORT_ENOUGH: usize = 60;
const CLOSE: f64 = 0.75;
/// Matching lines printed of the others.
const PART: usize = 6;

const COMMON: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from",
    "has", "have", "how", "in", "into", "is", "it", "its", "longer", "no", "not", "of", "on",
    "only", "or", "so", "that", "the", "their", "them", "then", "there", "they", "this", "to",
    "was", "what", "when", "where", "which", "while", "who", "why", "will", "with", "your",
];
const SHORT: &[(&str, &str)] = &[
    ("cmp", "compare"),
    ("cmp", "comparison"),
    ("fn", "function"),
    ("func", "function"),
    ("ctx", "context"),
    ("msg", "message"),
    ("btn", "button"),
    ("idx", "index"),
    ("len", "length"),
    ("cfg", "config"),
    ("cfg", "configuration"),
    ("pkg", "package"),
    ("db", "database"),
    ("err", "error"),
    ("arg", "argument"),
    ("req", "request"),
    ("res", "response"),
    ("dir", "directory"),
    ("env", "environment"),
    ("ptr", "pointer"),
    ("reg", "register"),
    ("addr", "address"),
    ("mul", "multiply"),
    ("div", "divide"),
    ("inst", "instruction"),
    ("ty", "type"),
    ("bb", "block"),
];

/// Two spellings of a word share their stem.
fn stem(word: &str) -> &str {
    let mut out = word;
    if word.len() > 4 {
        for end in [
            "ations", "ation", "ions", "ion", "ings", "ing", "ments", "ment", "ers", "ies", "ed",
            "er", "es", "or", "e", "y", "s",
        ] {
            if let Some(rest) = word.strip_suffix(end)
                && rest.len() >= 3
            {
                out = rest;
                break;
            }
        }
    } else if word.len() == 4 && word.ends_with('s') && !word.ends_with("ss") {
        out = &word[..3];
    }
    let bytes = out.as_bytes();
    let n = bytes.len();
    if n > 4 && n < word.len() && bytes[n - 1] == bytes[n - 2] {
        out = &out[..n - 1];
    }
    out
}

struct Term {
    word: String,
    stem: String,
    aliases: Vec<&'static str>,
}

impl Term {
    fn new(word: &str) -> Self {
        let word = word.to_lowercase();
        Self {
            stem: stem(&word).to_owned(),
            aliases: SHORT
                .iter()
                .filter(|(_, long)| *long == word)
                .map(|(s, _)| *s)
                .collect(),
            word,
        }
    }

    /// How well a part of an identifier stands for this word.
    fn fits(&self, part: &[u8]) -> bool {
        let same = |a: &[u8], b: &str| {
            a.len() == b.len()
                && a.iter()
                    .zip(b.bytes())
                    .all(|(x, y)| x.to_ascii_lowercase() == y)
        };
        let (n, m) = (part.len(), self.stem.len());
        if self.word.len() <= 3 || !self.word.is_ascii() {
            return same(part, &self.word) || (m == 3 && n == 4 && same(&part[..3], &self.stem));
        }
        (n >= m && n <= m + 5 && same(&part[..m], &self.stem))
            || (n >= 4 && n < self.word.len() && same(part, &self.word[..n]))
            || self.aliases.iter().any(|a| same(part, a))
    }
}

/// Splits text into the parts of its identifiers: parseHTTPUrl2 has parse,
/// HTTP and Url2.
pub fn words(text: &str, mut visit: impl FnMut(usize, &[u8])) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            if bytes[i].is_ascii_uppercase() {
                let next = bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
                if !bytes[i - 1].is_ascii_uppercase() || next {
                    break;
                }
            }
            i += 1;
        }
        visit(start, &bytes[start..i]);
    }
}

struct Query {
    terms: Vec<Term>,
    /// Identifiers of several words, which also count as a whole.
    names: Vec<String>,
    whole: AhoCorasick,
    /// Which words can start with a byte.
    starts: [u32; 256],
}

impl Query {
    fn new(words: &[String]) -> Self {
        let mut terms: Vec<Term> = vec![];
        let text = words.join(" ");
        self::words(&text, |_, part| {
            let word = String::from_utf8_lossy(part).to_lowercase();
            if COMMON.contains(&word.as_str()) || word.len() < 2 || terms.len() == 24 {
                return;
            }
            let term = Term::new(&word);
            if !terms.iter().any(|t| t.stem == term.stem) {
                terms.push(term);
            }
        });
        let mut starts = [0; 256];
        for (i, term) in terms.iter().enumerate() {
            for word in term.aliases.iter().copied().chain([term.word.as_str()]) {
                let first = word.as_bytes()[0];
                starts[usize::from(first)] |= 1 << i;
                starts[usize::from(first.to_ascii_uppercase())] |= 1 << i;
            }
        }
        let mut names: Vec<String> = vec![];
        for name in text.split(|c: char| !identifier(c)) {
            let mut count = 0;
            self::words(name, |_, _| count += 1);
            if count > 1 && !names.iter().any(|n| n == name) {
                names.push(name.to_owned());
            }
        }
        names.truncate(32 - terms.len());
        Self {
            terms,
            // Of names that start alike only the longest can match as a whole.
            whole: AhoCorasick::builder()
                .match_kind(aho_corasick::MatchKind::LeftmostLongest)
                .build(&names)
                .expect("a few short names"),
            names,
            starts,
        }
    }

    fn len(&self) -> usize {
        self.terms.len() + self.names.len()
    }

    /// Every match in order: its offset and the number of the word.
    fn matches(&self, text: &str, mut visit: impl FnMut(usize, usize)) {
        let inside = |i: Option<char>| i.is_some_and(identifier);
        let mut whole = self
            .whole
            .find_iter(text)
            .filter(|m| {
                !self.names.is_empty()
                    && !inside(text[..m.start()].chars().next_back())
                    && !inside(text[m.end()..].chars().next())
            })
            .map(|m| (m.start(), self.terms.len() + m.pattern().as_usize()))
            .peekable();
        words(text, |at, part| {
            while let Some((at, name)) = whole.next_if(|(start, _)| *start <= at) {
                visit(at, name);
            }
            let mut left = self.starts[usize::from(part[0])];
            while left != 0 {
                let i = left.trailing_zeros() as usize;
                left &= left - 1;
                if self.terms[i].fits(part) {
                    visit(at, i);
                }
            }
        });
    }

    fn mask(&self, text: &str) -> u32 {
        let mut mask = 0;
        self.matches(text, |_, t| mask |= 1 << t);
        mask
    }
}

fn identifier(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

fn weigh(mask: u32, weights: &[f64]) -> f64 {
    let bits = weights.iter().enumerate();
    bits.filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, w)| w)
        .sum()
}

/// What a scan keeps of a file.
struct Sketch {
    path: String,
    all: u32,
    named: u32,
    /// Which words come close together.
    blocks: Vec<u32>,
}

pub struct Found {
    pub path: String,
    pub text: Arc<str>,
    pub decl: Decl,
    pub score: f64,
    /// Matched words by line, counted from the first line of the file.
    marks: Vec<(usize, u32)>,
}

impl Found {
    /// Rust keeps tests next to the code.
    pub fn test(&self) -> bool {
        is_test(&self.path) || self.decl.path.iter().any(|p| p == "tests" || p == "test")
    }
}

fn sketch(query: &Query, path: &str, text: &str) -> Option<Sketch> {
    let mut blocks: Vec<u32> = vec![];
    let (mut line, mut seen) = (0, 0);
    let bytes = text.as_bytes();
    query.matches(text, |at, t| {
        line += bytes[seen..at].iter().filter(|b| **b == b'\n').count();
        seen = at;
        let block = line / BLOCK;
        if blocks.len() <= block {
            blocks.resize(block + 1, 0);
        }
        blocks[block] |= 1 << t;
    });
    let named = query.mask(path);
    let all = blocks.iter().fold(0, |a, b| a | b);
    if all == 0 {
        return None;
    }
    let mut near: Vec<u32> = (0..blocks.len())
        .map(|i| blocks[i] | blocks.get(i + 1).copied().unwrap_or(0))
        .collect();
    near.sort_unstable();
    near.dedup();
    Some(Sketch {
        path: path.to_owned(),
        all,
        named,
        blocks: near,
    })
}

/// The comment right above a declaration.
fn comment(text: &str, start: usize) -> usize {
    let mut from = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let first = from;
    while from > 0 {
        let above = text[..from - 1].rfind('\n').map_or(0, |i| i + 1);
        let line = text[above..from].trim();
        let part = ["//", "/*", "*", "#"].iter().any(|s| line.starts_with(s));
        if !part || first - above > 6000 {
            break;
        }
        from = above;
    }
    from
}

fn rank(query: &Query, weights: &[f64], file: &Sketch, text: &str) -> Vec<Found> {
    let shared: Arc<str> = text.into();
    let Some(index) = Index::new(Path::new(&file.path), text, |_| true) else {
        return vec![];
    };
    // Functions, types and the constants of a module.
    let decls: Vec<&Decl> = index
        .decls
        .iter()
        .filter(|d| !d.detail || d.path.len() == 1)
        .collect();
    let mut starts: Vec<usize> = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let spans: Vec<(usize, usize)> = decls
        .iter()
        .map(|d| (comment(text, d.span.start), d.span.end))
        .collect();
    let mut order: Vec<usize> = (0..decls.len()).collect();
    order.sort_by_key(|&i| (spans[i].0, std::cmp::Reverse(spans[i].1)));
    #[derive(Clone, Default)]
    struct Tally {
        name: u32,
        doc: u32,
        head: u32,
        body: Vec<u16>,
        marks: Vec<(usize, u32)>,
    }
    let mut tally = vec![Tally::default(); decls.len()];
    let (mut open, mut next) = (Vec::<usize>::new(), 0);
    query.matches(text, |at, t| {
        while next < order.len() && spans[order[next]].0 <= at {
            open.push(order[next]);
            next += 1;
        }
        while open.last().is_some_and(|&i| spans[i].1 <= at) {
            open.pop();
        }
        let Some(&i) = open.iter().rev().find(|&&i| spans[i].1 > at) else {
            return;
        };
        let (d, own) = (decls[i], &mut tally[i]);
        let line = starts.partition_point(|s| *s <= at);
        match own.marks.last_mut() {
            Some((l, mask)) if *l == line => *mask |= 1 << t,
            _ => own.marks.push((line, 1 << t)),
        }
        if at < d.span.start {
            own.doc |= 1 << t;
        } else if (d.at..d.at + d.name().len()).contains(&at) {
            own.name |= 1 << t;
        } else if at < d.head && !d.detail && line < d.lines.0 + 8 {
            own.head |= 1 << t;
        } else {
            own.body.resize(weights.len(), 0);
            own.body[t] = own.body[t].saturating_add(1);
        }
    });
    let mut out = vec![];
    for (d, own) in decls.iter().zip(tally) {
        let traits = Traits {
            name: own.name,
            doc: own.doc,
            head: own.head,
            owner: query.mask(&d.path[..d.path.len() - 1].join(" ")),
            file: file.named,
            lines: d.lines.1 + 1 - d.lines.0,
            data: d.detail || d.head >= d.span.end,
            body: own.body,
        };
        let score = traits.score(weights, &P);
        if score > 0.0 {
            out.push(Found {
                path: file.path.clone(),
                text: shared.clone(),
                decl: (*d).clone(),
                score,
                marks: own.marks,
            });
        }
    }
    out
}

/// Where each word appears in a declaration, one bit per word.
struct Traits {
    name: u32,
    doc: u32,
    head: u32,
    owner: u32,
    file: u32,
    lines: usize,
    data: bool,
    body: Vec<u16>,
}

impl Traits {
    fn score(&self, weights: &[f64], p: &[f64; 11]) -> f64 {
        let whole: f64 = weights.iter().sum();
        let (mut score, mut covered) = (0.0, 0.0);
        let long = 1.0 + self.lines as f64 / p[5];
        for (t, weight) in weights.iter().enumerate() {
            let has = |mask: u32, value: f64| if mask & (1 << t) != 0 { value } else { 0.0 };
            let count = f64::from(self.body.get(t).copied().unwrap_or(0));
            let own = [
                has(self.name, p[0]),
                has(self.doc, p[1]),
                has(self.head, p[2]),
                p[3] * count / (count + p[4]) / long,
            ];
            let (mut best, mut sum) = (0.0_f64, 0.0);
            for value in own
                .into_iter()
                .chain([has(self.owner, p[6]), has(self.file, p[7])])
            {
                best = best.max(value);
                sum += value;
            }
            score += weight * (best + p[8] * (sum - best));
            if own.iter().any(|v| *v > 0.0) {
                covered += weight;
            }
        }
        if covered == 0.0 {
            return 0.0;
        }
        let kind = if self.data { p[10] } else { 1.0 };
        score * kind * (p[9] + (1.0 - p[9]) * covered / whole)
    }
}

/// Weights for a word in the name, the comment and the signature, then for the
/// body: weight, half of it at this many uses, and lines that halve it. Then
/// for the enclosing type and the file path, what further places add, what
/// remains when few words match, and how types compare with functions. Tuned
/// on commits of two repositories (docs/benchmarks.md).
const P: [f64; 11] = [1.5, 0.45, 0.3, 1.6, 3.5, 1500.0, 1.2, 2.6, 0.4, 0.15, 0.65];

/// Declarations from the best match down, the weight of each word, and
/// whether files were skipped.
pub fn ranked(
    base: &Base,
    words: &[String],
    scope: &Scope,
) -> Result<(Vec<Found>, Vec<f64>, bool)> {
    let query = Query::new(words);
    ensure!(!query.terms.is_empty(), "describe the code in a few words");
    let (seen, partial) = search(
        &base.root,
        "",
        |rel| scope.accepts(rel) && !rel.ends_with(".d.ts"),
        |out: &mut (usize, Vec<Sketch>), rel, text| {
            out.0 += 1;
            out.1.extend(sketch(&query, rel, text));
        },
    );
    let total: usize = seen.iter().map(|s| s.0).sum();
    let mut files: Vec<Sketch> = seen.into_iter().flat_map(|s| s.1).collect();
    let weights: Vec<f64> = (0..query.len())
        .map(|t| {
            let with = files.iter().filter(|f| f.all & (1 << t) != 0).count() as f64;
            (1.0 + total as f64 / (with + 0.5)).ln()
        })
        .collect();
    let value = |f: &Sketch| {
        let near = f.blocks.iter().map(|m| weigh(*m, &weights));
        let near = near.fold(0.0, f64::max);
        near + 0.6 * weigh(f.named, &weights) + 0.2 * weigh(f.all, &weights)
    };
    files.sort_by_cached_key(|f| (-(value(f) * 1000.0) as i64, f.path.clone()));
    // Tests repeat the words of what they test, so they are judged apart.
    let (mut tests, mut code): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| is_test(&f.path));
    code.truncate(PARSED);
    tests.truncate(PARSED / 4);
    code.append(&mut tests);
    let (next, out, root) = (AtomicUsize::new(0), Mutex::new(vec![]), &base.root);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) {
            s.spawn(|| {
                while let Some(file) = code.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Ok(bytes) = std::fs::read(root.join(&file.path)) {
                        let text = String::from_utf8_lossy(&bytes);
                        let list = rank(&query, &weights, file, &text);
                        out.lock().unwrap().extend(list);
                    }
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    let place = |f: &Found| {
        let exact = words.iter().any(|w| w == f.decl.name());
        (!exact, f.path.clone(), f.decl.at)
    };
    out.sort_by(|a, b| {
        let better = b.score.total_cmp(&a.score);
        better.then_with(|| place(a).cmp(&place(b)))
    });
    Ok((out, weights, partial))
}

/// The lines of a long declaration where most words meet, rare words first.
fn lines(f: &Found, weights: &[f64], limit: usize) -> Vec<usize> {
    let first = f.decl.lines.0;
    let mut spots: Vec<(usize, u32)> = f.marks.clone();
    spots.retain(|(line, _)| *line >= first);
    let value = |mask: u32| (weigh(mask, weights) * 1000.0) as i64;
    spots.sort_by_key(|(line, mask)| (std::cmp::Reverse(value(*mask)), *line));
    let mut keep: Vec<usize> = spots
        .into_iter()
        .map(|(line, _)| line)
        .take(limit)
        .collect();
    keep.push(first);
    keep.sort_unstable();
    keep.dedup();
    keep
}

/// One line per file. The best names keep their order: only neighbors share a
/// line there, and nothing further down joins them.
fn by_file<'a>(names: impl Iterator<Item = (&'a str, String)>) -> Vec<(&'a str, Vec<String>)> {
    let mut files: Vec<(&str, Vec<String>)> = vec![];
    let mut rest = 0;
    for (i, (path, name)) in names.enumerate() {
        if i == BEST {
            rest = files.len();
        }
        let from = if i < BEST {
            files.len().saturating_sub(1)
        } else {
            rest
        };
        match files[from..].iter().rposition(|(known, _)| *known == path) {
            Some(at) => files[from + at].1.push(name),
            None => files.push((path, vec![name])),
        }
    }
    files
}

pub fn cli(args: &[String]) -> Result<()> {
    let flags = ["--lines", "--within", "--no-tests"];
    let Some(options) = Options::parse(args, USAGE, TEXT, &flags)? else {
        return Ok(());
    };
    let base = Base::find()?;
    let scope = options.scope(&base)?;
    let (list, weights, partial) = ranked(&base, &options.words, &scope)?;
    ensure!(!list.is_empty(), "nothing matches these words");
    let (tests, code): (Vec<_>, Vec<_>) = list.into_iter().partition(Found::test);
    let mut out = BufWriter::new(io::stdout().lock());
    let row = |f: &Found| {
        let (first, last) = f.decl.lines;
        let sign = signature(&f.text, &f.decl);
        format!(
            "{}:{first}-{last} {}",
            base.show(&f.path),
            short(&sign, 130)
        )
    };
    if partial {
        eprintln!("some files were too large or not read in time");
    }
    if options.lines {
        for f in code.iter().take(LIST) {
            if !emit(&mut out, &row(f))? {
                return Ok(());
            }
        }
        for f in tests.iter().take(TESTS) {
            if !emit(&mut out, &format!("{} [test]", row(f)))? {
                return Ok(());
            }
        }
        finish(&mut out)?;
        return Ok(());
    }
    // Names alone, so that many fit. Far down the list there is often still
    // the right one. The first ones keep their order.
    for (title, list, limit) in [("", &code[..], ROWS), ("tests:", &tests[..], TESTS)] {
        if !list.is_empty() && !title.is_empty() {
            emit(&mut out, title)?;
        }
        let names = list.iter().take(limit).map(|f| {
            let (first, last) = f.decl.lines;
            let mut name = format!("{} {first}", short(&f.decl.label(), 60));
            if last > first {
                name += &format!("-{last}");
            }
            (&*f.path, name)
        });
        for (path, names) in by_file(names) {
            if !emit(
                &mut out,
                &format!("{}: {}", base.show(path), names.join(", ")),
            )? {
                return Ok(());
            }
        }
    }
    emit(&mut out, "(st show -s NAME... prints any of these)")?;
    let mut left = TOTAL;
    for (i, f) in code.iter().take(CODE).enumerate() {
        let (first, last) = f.decl.lines;
        let count = last + 1 - first;
        // A part of the right function only makes the reader ask for the rest.
        let whole = count <= left
            && (i == 0
                || count <= SHORT_ENOUGH && f.score > code[0].score * CLOSE
                || count <= PART + 2);
        let title = format!("{}:{first}-{last} {}", base.show(&f.path), f.decl.label());
        let keep = if whole {
            left -= count;
            emit(&mut out, &title)?;
            (first..=last).collect()
        } else {
            emit(&mut out, &format!("{title}, matching lines:"))?;
            lines(f, &weights, if i == 0 { 3 * PART } else { PART })
        };
        let all: Vec<&str> = f.text.lines().collect();
        for line in keep {
            let text = all.get(line - 1).unwrap_or(&"");
            let text = if whole {
                (*text).to_owned()
            } else {
                short(text, 140)
            };
            let row = if whole {
                text
            } else {
                format!("{line}\t{text}")
            };
            if !emit(&mut out, &row)? {
                return Ok(());
            }
        }
    }
    finish(&mut out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_names_keep_their_order() {
        let ranked = ["a", "a", "b", "a", "b", "c", "b", "a", "c"];
        let names = ranked
            .iter()
            .enumerate()
            .map(|(i, path)| (*path, i.to_string()));
        let lines: Vec<_> = by_file(names)
            .into_iter()
            .map(|(path, names)| format!("{path}: {}", names.join(" ")))
            .collect();
        assert_eq!(
            lines,
            ["a: 0 1", "b: 2", "a: 3", "b: 4 6", "c: 5 8", "a: 7"]
        );
    }
}
