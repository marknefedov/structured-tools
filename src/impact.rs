//! Small, explicitly sampled views of uses after an edit. The server
//! identifies the references. Nearby text is only a reading aid.
use crate::{McpSession, Result, calls, symbols};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::Command;

const USAGE: &str = "usage: structured-tools impact FILE [NAME...]";
const SAMPLES: usize = 3;

pub(crate) fn digest(text: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn clip(text: &str) -> String {
    let mut chars = text
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c });
    let mut result: String = chars.by_ref().take(108).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

// Show where a simple assignment's result appears next. No inference
// about ownership, aliasing or control flow follows from the spelling.
fn binding(prefix: &str) -> Option<&str> {
    let (left, right) = prefix.split_once('=')?;
    if right.contains(['=', '!', '<', '>']) {
        return None;
    }
    let left = left.trim_end().trim_end_matches(':').trim_end();
    let mut name = left;
    for keyword in ["const ", "let ", "var ", "mut "] {
        name = name.strip_prefix(keyword).unwrap_or(name);
    }
    let id = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    (name.chars().next().is_some_and(|c| !c.is_numeric()) && name != "_" && name.chars().all(id))
        .then_some(name)
}

#[derive(Default)]
pub(crate) struct Sample {
    uses: Vec<(bool, String, String)>,
    tests: Vec<String>,
}

impl Sample {
    pub fn add<'a>(
        &mut self,
        file: &str,
        line: usize,
        text: &str,
        column: usize,
        following: impl Iterator<Item = &'a str>,
    ) {
        let path = file.replace(char::is_control, " ");
        let prefix = &text[..column - 1];
        let excerpt = if prefix.trim_start().chars().take(80).count() == 80 {
            let (start, _) = prefix.char_indices().rev().nth(32).unwrap();
            format!("…{}", clip(&text[start..]))
        } else {
            clip(text)
        };
        let mut site = format!("{path}:{line} {excerpt}");
        if calls::test_path(file) {
            self.tests.push(site);
            return;
        }
        let mut follow = false;
        if let Some(name) = binding(prefix.trim_start()) {
            for (offset, next) in following.take(8).enumerate() {
                let t = next.trim();
                if t == "}"
                    || ["func ", "def ", "fn ", "function "]
                        .iter()
                        .any(|k| t.starts_with(k))
                {
                    break;
                }
                if t.starts_with("//") || t.starts_with('#') {
                    continue;
                }
                if t.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|token| token == name)
                {
                    site.push_str(&format!("  +{} {}", offset + 1, clip(t)));
                    follow = true;
                    break;
                }
            }
        }
        self.uses.push((!follow, file.to_owned(), site));
    }

    pub fn finish(mut self, skipped: usize) -> Value {
        let count = self.uses.len() + self.tests.len();
        // Prefer a local consumer, then spread the sample over files.
        self.uses.sort_by_key(|row| row.0);
        let mut seen = BTreeSet::new();
        let mut uses = vec![];
        let mut rest = vec![];
        for (_, path, row) in self.uses {
            if seen.insert(path) {
                uses.push(row);
            } else {
                rest.push(row);
            }
        }
        uses.extend(rest);
        uses.truncate(SAMPLES);
        self.tests.truncate(2);
        let omitted = count - uses.len() - self.tests.len() + skipped;
        let mut data = json!({"uses":uses,"tests":self.tests});
        if omitted != 0 {
            data["omitted"] = json!(omitted);
        }
        if skipped != 0 {
            data["unavailable"] = json!(skipped);
        }
        data
    }
}

// A zero-length range denotes a deletion at a boundary between lines.
type Span = (u64, u64);
fn hunks(diff: &str) -> Result<Vec<Span>> {
    let mut ranges = Vec::new();
    for line in diff.lines().filter(|s| s.starts_with("@@ ")) {
        let field = line
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.strip_prefix('+'))
            .ok_or("invalid diff hunk")?;
        let (start, count) = field.split_once(',').unwrap_or((field, "1"));
        let start = start.parse::<u64>()?;
        let count = count.parse::<u64>()?;
        let from = start
            .checked_sub(u64::from(count != 0))
            .ok_or("invalid diff position")?;
        ranges.push((from, from.checked_add(count).ok_or("invalid diff length")?));
    }
    ensure!(!ranges.is_empty(), "no unstaged hunks, supply symbol names");
    Ok(ranges)
}

// Keep outer functions and exported arrow functions. Picking a callback or
// local variable instead hides callers of the enclosing API. Insertions
// outside any supported symbol and deletions at a boundary remain unassigned.
fn touched(outline: &Value, ranges: &[Span]) -> (BTreeSet<String>, bool) {
    let mut spans = vec![];
    for row in symbols::rows(outline) {
        if !matches!(row["kind"].as_u64(), Some(6 | 9 | 12 | 13 | 14)) {
            continue;
        }
        let Some((a, start_col)) = symbols::coord(&row["range"]["start"]) else {
            continue;
        };
        let Some((b, col)) = symbols::coord(&row["range"]["end"]) else {
            continue;
        };
        spans.push(((a, start_col), (b, col), row));
    }
    spans.sort_by_key(|(a, b, _)| (*a, std::cmp::Reverse(*b)));
    let mut outer = vec![];
    let mut end = (0, 0);
    for (a, b, row) in spans {
        if b > a && b > end {
            outer.push((a.0, b.0.saturating_add(u64::from(b.1 != 0)), row));
            end = b;
        }
    }
    let mut names = BTreeSet::new();
    let mut partial = false;
    for &(from, until) in ranges {
        let idx = outer.partition_point(|(_, b, _)| *b <= from);
        let mut covered = from;
        for (a, b, row) in &outer[idx..] {
            if *a >= until {
                break;
            }
            partial |= *a > covered;
            covered = *b;
            names.insert(format!("/{}", row["name_path"].as_str().unwrap()));
        }
        partial |= covered < until || covered == from;
    }
    (names, partial)
}

pub fn cli(args: &[OsString]) -> Result<()> {
    let args = args
        .iter()
        .map(|a| a.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let Some((&file, supplied)) = args.split_first() else {
        return Err(USAGE.into());
    };
    if matches!(file, "-h" | "--help") {
        println!(
            "{USAGE}\nSample three project uses and two test references per symbol. Without names, use unstaged Git hunks. +N shows the next nearby line mentioning an assigned name. Samples are incomplete. Run tests."
        );
        return Ok(());
    }
    ensure!(
        supplied.len() <= 16
            && args
                .iter()
                .all(|s| !s.trim().is_empty() && !s.starts_with('-')),
        "{USAGE}"
    );
    let mut session = McpSession::cli()?;
    let mut partial = false;
    let mut snapshot = None;
    let names = if supplied.is_empty() {
        let metadata = std::fs::symlink_metadata(file)?;
        ensure!(
            metadata.is_file() && metadata.len() <= crate::lsp::MAX_SOURCE_BYTES,
            "expected a regular source file up to 4 MiB"
        );
        snapshot = Some(digest(&std::fs::read(file)?));
        let diff = Command::new("git")
            .args([
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--unified=0",
                "--inter-hunk-context=0",
                "--",
                file,
            ])
            .output()?;
        ensure!(
            diff.status.success(),
            "git diff failed, pass a tracked file or supply symbol names"
        );
        let ranges = hunks(std::str::from_utf8(&diff.stdout).map_err(|_| "expected UTF-8 diff")?)?;
        let params = json!({"name":"symbols","arguments":{"path":file,"_snapshot":snapshot}});
        let (outline, _) = calls::query_session(&mut session, &params)?;
        let (names, gaps) = touched(&outline, &ranges);
        partial = gaps || names.len() > 16;
        ensure!(
            !names.is_empty(),
            "could not resolve edited lines, pass symbol names"
        );
        names.into_iter().take(16).collect::<Vec<_>>()
    } else {
        supplied.iter().map(|s| s.to_string()).collect()
    };
    let params = json!({"name":"references","arguments":{"path":file,"names":names,"within":".","format":"impact","_snapshot":snapshot}});
    let (rows, _) = calls::query_session(&mut session, &params)?;
    let mut out = io::stdout().lock();
    for name in names {
        let row = &rows[&name];
        let name = clip(name.trim_start_matches('/'));
        if let Some(error) = row["error"].as_str() {
            eprintln!("{name}: {}", clip(error));
            partial = true;
            continue;
        }
        let more = row["omitted"].as_u64().unwrap_or(0);
        if more != 0 {
            writeln!(out, "{name} (sample, {more} more lines)")?;
        } else if row["uses"] == json!([]) && row["tests"] == json!([]) {
            writeln!(
                out,
                "{name}: no uses returned, check text matches and indirect calls"
            )?;
        } else {
            writeln!(out, "{name} (sample)")?;
        }
        for (key, prefix) in [("uses", ""), ("tests", "test ")] {
            for line in row[key].as_array().ok_or("invalid impact sample")? {
                writeln!(out, "{prefix}{}", line.as_str().ok_or("invalid site")?)?;
            }
        }
        partial |= row["unavailable"].is_number();
    }
    ensure!(
        !partial,
        "some changed lines or references were unavailable, verify the diff"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_result_mentions_and_separates_tests() {
        let mut sample = Sample::default();
        for path in [
            "a.go",
            "b.go",
            "b.go",
            "c.go",
            "z_test.go",
            "w_test.go",
            "u_test.go",
        ] {
            sample.add(path, 2, "f()", 1, std::iter::empty());
        }
        let following = ["// foo", "foo2++", "normalize(foo)"];
        sample.add("d.go", 5, "foo := f()", 8, following.into_iter());
        let row = sample.finish(1);
        assert_eq!(
            row["uses"],
            json!([
                "d.go:5 foo := f()  +3 normalize(foo)",
                "a.go:2 f()",
                "b.go:2 f()"
            ])
        );
        assert_eq!(row["tests"], json!(["z_test.go:2 f()", "w_test.go:2 f()"]));
        assert_eq!(row["omitted"], 4);
        assert_eq!(row["unavailable"], 1);
        assert_eq!(binding("const foo = client."), Some("foo"));
        assert_eq!(binding("let mut data = "), Some("data"));
        assert_eq!(binding("a == "), None);
        assert_eq!(binding("a, b := "), None);
        assert_eq!(binding("state.data = "), None);
    }

    #[test]
    fn keeps_long_paths_and_shows_the_reference_on_long_lines() {
        let path = format!("{}/source.rs", "deep/".repeat(26));
        let prefix = "λ".repeat(120);
        let mut sample = Sample::default();
        sample.add(
            &path,
            4,
            &format!("{prefix} f()"),
            prefix.len() + 2,
            std::iter::empty(),
        );
        let data = sample.finish(0);
        let site = data["uses"][0].as_str().unwrap();
        assert!(site.starts_with(&path) && site.ends_with("f()"));
    }

    #[test]
    fn change_ranges_preserve_outer_callers_and_gaps() {
        let diff = "@@ -1 +2 @@ f\n+++not a header\n@@ -3,4 +4,0 @@\n@@ -9 +7,2 @@ g";
        let ranges = hunks(diff).unwrap();
        assert_eq!(ranges, [(1, 2), (4, 4), (6, 8)]);
        assert!(hunks("@@ -1 +0 @@").is_err());
        assert!(hunks("no hunks").is_err());
        let symbol = |name: &str, first: u64, last: u64| {
            json!({"kind":12,"name":name,
            "range":{"start":{"line":first,"character":0},"end":{"line":last,"character":0}}})
        };
        let mut f = symbol("f", 1, 5);
        f["children"] = json!([symbol("local", 1, 3)]);
        let outline = json!([f, symbol("g", 6, 8)]);
        let (names, gap) = touched(&outline, &ranges);
        assert!(!gap);
        assert_eq!(names, BTreeSet::from(["/f".into(), "/g".into()]));
        let mut first = symbol("left", 0, 0);
        first["range"]["end"]["character"] = json!(10);
        let mut second = symbol("right", 0, 1);
        second["range"]["start"]["character"] = json!(11);
        assert_eq!(touched(&json!([second, first]), &[(0, 1)]).0.len(), 2);
        for range in [(0, 2), (4, 7), (1, 1), (5, 5), (8, 9)] {
            assert!(touched(&outline, &[range]).1);
        }
    }
}
