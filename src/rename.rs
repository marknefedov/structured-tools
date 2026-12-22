//! Rename declarations and every reference, then account for what is left.
use crate::index::parse;
use crate::lsp::{Encoding, items, path as uri_path, position, relative};
use crate::query::Session;
use crate::scan::Known;
use crate::target::{Target, find, targets};
use crate::{Options, Result};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub const USAGE: &str = "st rename OLD=NEW... [FILE OLD=NEW...] [--dry-run] [--no-comments]";

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

struct Change {
    path: String,
    before: String,
    edits: Vec<Edit>,
}

#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    moves: Vec<(PathBuf, PathBuf)>,
    comments: usize,
}

impl Change {
    fn after(&self) -> String {
        let mut out = String::with_capacity(self.before.len());
        let mut from = 0;
        for e in &self.edits {
            out += &self.before[from..e.start];
            out += &e.text;
            from = e.end;
        }
        out + &self.before[from..]
    }
}

// OLD=NEW pairs, FILE OLD=NEW pairs, or the plain forms OLD NEW and FILE OLD NEW.
fn jobs(words: &[String]) -> Result<Vec<(Option<&str>, &str, &str)>> {
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    if !words.iter().any(|w| w.contains('=')) {
        return match words[..] {
            [old, new] => Ok(vec![(None, old, new)]),
            [file, old, new] => Ok(vec![(Some(file), old, new)]),
            _ => Err(format!("usage: {USAGE}").into()),
        };
    }
    let (mut out, mut file) = (vec![], None);
    for word in words {
        match word.rsplit_once('=') {
            Some((old, new)) if !old.is_empty() && !new.is_empty() => out.push((file, old, new)),
            Some(_) => return Err(format!("usage: {USAGE}").into()),
            None => file = Some(word),
        }
    }
    Ok(out)
}

fn plan(
    session: &Session,
    target: &Target,
    data: &Value,
    encoding: Encoding,
    comments: bool,
) -> Result<Plan> {
    let mut rows: Vec<(String, &Value)> = vec![];
    let mut out = Plan::default();
    if let Some(list) = data["documentChanges"].as_array() {
        for change in list {
            match change["kind"].as_str() {
                None => {
                    let uri = change["textDocument"]["uri"].as_str().unwrap_or_default();
                    rows.push((uri.to_owned(), &change["edits"]));
                }
                Some("rename") => {
                    let side = |key: &str| change[key].as_str().and_then(uri_path);
                    let pair = side("oldUri").zip(side("newUri"));
                    out.moves.push(pair.ok_or("unreadable file rename")?);
                }
                Some(kind) => return Err(format!("the server wants to {kind} a file").into()),
            }
        }
    } else {
        let changes = data["changes"].as_object();
        rows.extend(
            changes
                .into_iter()
                .flatten()
                .map(|(uri, edits)| (uri.clone(), edits)),
        );
    }
    ensure!(
        !rows.is_empty() || !out.moves.is_empty(),
        "the server found nothing to rename"
    );
    let name = target.name().trim_start_matches('#');
    let owner = target.label.rsplit('.').nth(1).unwrap_or_default();
    for (uri, edits) in rows {
        let path = uri_path(&uri).ok_or_else(|| format!("not a local file: {uri}"))?;
        let real = path.canonicalize().unwrap_or(path);
        let rel = relative(&session.base.root, crate::lsp::plain(&real))
            .ok_or_else(|| format!("{} is outside the repository", real.display()))?;
        let before = fs::read_to_string(&real).map_err(|e| format!("{rel}: {e}"))?;
        let mut starts = vec![0];
        starts.extend(before.match_indices('\n').map(|(i, _)| i + 1));
        let offset = |p: &Value| {
            let (line, column) = position(p)?;
            let start = *starts.get(line)?;
            let row = before[start..].split(['\n', '\r']).next()?;
            Some(start + encoding.byte(row, column)?)
        };
        let tree = parse(Path::new(&rel), &before);
        let mut list = vec![];
        for edit in items(edits) {
            let range = offset(&edit["range"]["start"]).zip(offset(&edit["range"]["end"]));
            let (start, end) = range
                .filter(|(a, b)| a <= b)
                .ok_or_else(|| format!("{rel} changed during the rename, retry"))?;
            // Only whole old names and insertions belong in a rename. Anything
            // else means the server worked from different text.
            let old = &before[start..end];
            let line = before[..start].matches('\n').count() + 1;
            ensure!(
                old.is_empty() || old.contains(name),
                "unexpected edit of {old:?} at {rel}:{line}, nothing written"
            );
            let comment = tree.as_ref().is_some_and(|t| {
                let node = t.root_node().descendant_for_byte_range(start, end);
                node.is_some_and(|n| n.kind().contains("comment"))
            });
            if comment {
                // gopls also edits big.Int.Sign in the comments of another Sign.
                let prefix = before[..start].trim_end_matches(['.', ')']);
                let word = |c: char| c == '_' || c.is_alphanumeric();
                let qualifier = &prefix[prefix.trim_end_matches(word).len()..];
                let qualified = prefix.len() < start;
                if !comments || qualified && qualifier != owner {
                    out.comments += 1;
                    continue;
                }
            }
            list.push(Edit {
                start,
                end,
                text: edit["newText"].as_str().unwrap_or_default().to_owned(),
            });
        }
        list.sort_by_key(|e| (e.start, e.end));
        list.dedup_by(|b, a| (a.start, a.end) == (b.start, b.end) && a.text == b.text);
        ensure!(
            list.windows(2).all(|w| w[0].end <= w[1].start),
            "overlapping edits in {rel}"
        );
        if !list.is_empty() {
            out.changes.push(Change {
                path: rel,
                before,
                edits: list,
            });
        }
    }
    out.changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn replace(path: &Path, text: &str) -> io::Result<()> {
    let temp = path.with_file_name(format!(
        ".{}.{}.st",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let write = || {
        fs::write(&temp, text)?;
        fs::set_permissions(&temp, path.metadata()?.permissions())?;
        fs::rename(&temp, path)
    };
    write().inspect_err(|_| _ = fs::remove_file(&temp))
}

// All files or none. A failed write restores the ones before it.
fn write(root: &Path, plan: &Plan) -> Result<()> {
    for (i, change) in plan.changes.iter().enumerate() {
        let path = root.join(&change.path);
        let same = fs::read_to_string(&path).is_ok_and(|now| now == change.before);
        let done = if same {
            replace(&path, &change.after())
        } else {
            Err(io::Error::other("changed during the rename"))
        };
        if let Err(e) = done {
            for old in &plan.changes[..i] {
                replace(&root.join(&old.path), &old.before)?;
            }
            return Err(format!("{}: {e}. Nothing written", change.path).into());
        }
    }
    for (from, to) in &plan.moves {
        fs::rename(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
    }
    Ok(())
}

fn known(plan: &Plan) -> Known {
    let mut out = Known::new();
    for change in &plan.changes {
        let spots = change.edits.iter().map(|e| {
            let (line, _, column) = crate::index::place(&change.before, e.start);
            (line - 1, column)
        });
        out.entry(change.path.clone()).or_default().extend(spots);
    }
    out
}

fn lookup(s: &mut Session, file: Option<&str>, old: &str) -> Result<Target> {
    let Some(file) = file else {
        return find(&s.base, old);
    };
    ensure!(s.base.file(file).is_some(), "no file {file}");
    let words = [file.to_owned(), old.to_owned()];
    targets(&s.base, &mut s.client, &words).swap_remove(0).1
}

fn job(
    s: &mut Session,
    (file, old, new): (Option<&str>, &str, &str),
    options: &Options,
) -> Result<()> {
    // Look the name up again for each job, since the last one moved text.
    let target = lookup(s, file, old)?;
    let path = s.base.root.join(&target.path);
    let at = Some((target.line, target.column));
    let extra = json!({"newName":new});
    let (data, encoding) = s.client.ask(&path, at, "textDocument/rename", extra)?;
    let plan = plan(s, &target, &data, encoding, !options.no_comments)?;
    let audit = s.audit(&target, &known(&plan), |_| true)?;
    let edits: usize = plan.changes.iter().map(|c| c.edits.len()).sum();
    let mut out = io::stdout().lock();
    if !options.dry_run {
        write(&s.base.root, &plan)?;
    } else {
        for change in &plan.changes {
            for e in &change.edits {
                let (line, text, column) = crate::index::place(&change.before, e.start);
                let row = format!("{}:{line}:{}:{text}", s.base.show(&change.path), column + 1);
                if !crate::query::emit(&mut out, &row)? {
                    return Ok(());
                }
            }
        }
    }
    let s1 = |n: usize| if n == 1 { "" } else { "s" };
    let files = plan.changes.len();
    let mut lines = vec![format!(
        "{} -> {new}: {edits} edit{} in {files} file{}{}",
        target.label,
        s1(edits),
        s1(files),
        if options.dry_run {
            ". Nothing written"
        } else {
            ""
        }
    )];
    for (from, to) in &plan.moves {
        lines.push(format!("moves {} to {}", from.display(), to.display()));
    }
    if plan.comments > 0 {
        lines.push(format!(
            "left {} comment mention{} unchanged",
            plan.comments,
            s1(plan.comments)
        ));
    }
    if let Some(audit) = audit {
        if options.strict {
            crate::LEFT.fetch_add(audit.open(), Ordering::Relaxed);
        }
        lines.extend(audit.report(target.name(), |p| s.base.show(p)));
    }
    for line in lines {
        if options.dry_run {
            eprintln!("{line}");
        } else {
            // The files are written, so a closed pipe must not stop the next pair.
            crate::query::emit(&mut out, &line)?;
        }
    }
    Ok(())
}

pub fn cli(args: &[String]) -> Result<()> {
    let text = format!(
        "Rename declarations and every reference across files with the project's language server. OLD is a name such as Heap.Delete, looked up in the whole repository, or path:line:col. A FILE applies to the pairs after it.\n  st rename Heap.Delete=Remove Queue.pop=take src/base.ts _add=_track\nAll files are written, or none. --dry-run only prints the lines it would edit.\nIt also accounts for every other match of the old name and lists any the server could not see, with the reason. --no-comments leaves comments alone. --strict exits with status 3 when such lines remain, after writing the files.\n{}",
        "OLD NEW works for a single rename."
    );
    let Some(options) = Options::parse(
        args,
        USAGE,
        &text,
        &["--dry-run", "--no-comments", "--strict"],
    )?
    else {
        return Ok(());
    };
    let list = jobs(&options.words)?;
    let mut session = Session::new()?;
    // A typing mistake in the last pair must not leave the others written.
    for (i, (file, old, new)) in list.iter().enumerate() {
        ensure!(!new.contains(char::is_whitespace), "{new:?} is not a name");
        let last = old.rsplit(['.', ':']).next().unwrap_or(old);
        if !list[..i].iter().any(|(_, _, new)| *new == last) {
            lookup(&mut session, *file, old).map_err(|e| format!("{old}: {e}"))?;
        }
    }
    for (i, one) in list.iter().enumerate() {
        job(&mut session, *one, &options).map_err(|e| {
            let done = if !options.dry_run && i > 0 {
                format!(" ({i} already written)")
            } else {
                String::new()
            };
            format!("{}: {e}{done}", one.1)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_forms() {
        let words = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(jobs(&words("A.b c")).unwrap(), [(None, "A.b", "c")]);
        assert_eq!(
            jobs(&words("a.go b c")).unwrap(),
            [(Some("a.go"), "b", "c")]
        );
        let list = words("A.b=c a.ts d=e f=g b.ts h=i");
        assert_eq!(
            jobs(&list).unwrap(),
            [
                (None, "A.b", "c"),
                (Some("a.ts"), "d", "e"),
                (Some("a.ts"), "f", "g"),
                (Some("b.ts"), "h", "i")
            ]
        );
        for bad in ["a", "=b", "a=", "a b c d"] {
            assert!(jobs(&words(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn write_everything_or_nothing() {
        let dir = std::env::temp_dir().join(format!("st-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a"), "x y x\r\n").unwrap();
        fs::write(dir.join("b"), "x").unwrap();
        let change = |path: &str, before: &str, starts: &[usize]| Change {
            path: path.into(),
            before: before.into(),
            edits: starts
                .iter()
                .map(|&start| Edit {
                    start,
                    end: start + 1,
                    text: "long".into(),
                })
                .collect(),
        };
        let mut plan = Plan {
            changes: vec![
                change("a", "x y x\r\n", &[0, 4]),
                change("b", "stale", &[0]),
            ],
            ..Plan::default()
        };
        assert!(
            write(&dir, &plan)
                .unwrap_err()
                .to_string()
                .contains("Nothing written")
        );
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "x y x\r\n");
        plan.changes.pop();
        write(&dir, &plan).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("a")).unwrap(),
            "long y long\r\n"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(known(&plan)["a"].len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
