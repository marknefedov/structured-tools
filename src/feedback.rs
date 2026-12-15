//! A bounded comparison on the editing server. No workspace scan, extra
//! server startup or mutation is needed to collect feedback.
use crate::{
    edits::{Kind, Plan},
    lsp::*,
    mux::Pool,
    symbols::display_path,
    tools::Source,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

const FILES: usize = 4;
const MESSAGES: usize = 6;
const BEFORE: Duration = Duration::from_millis(850);
const AFTER: Duration = Duration::from_millis(1200);

pub struct Feedback {
    group: u64,
    files: Vec<Target>,
    total: usize,
    sampled_changes: usize,
    signature: bool,
    dependents: usize,
}

struct Target {
    path: PathBuf,
    label: String,
    expected: String,
    baseline: Option<Vec<Issue>>,
}

#[derive(PartialEq, Eq, Hash)]
struct Issue {
    line: u64,
    key: Key,
}

// A shifted line alone does not make an existing warning new. Keep
// multiplicities so one pre-existing occurrence cannot hide another.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    severity: u64,
    source: String,
    code: Value,
    message: String,
}

fn issues(data: &Value) -> Option<Vec<Issue>> {
    let rows = data.get("items").unwrap_or(data).as_array()?;
    let mut list = Vec::new();
    for row in rows {
        let severity = row["severity"].as_u64().unwrap_or(0);
        if matches!(severity, 3 | 4) {
            continue;
        }
        let line = row["range"]["start"]["line"].as_u64()?.checked_add(1)?;
        let key = Key {
            severity,
            source: row["source"].as_str().unwrap_or_default().into(),
            code: row["code"].clone(),
            message: row["message"].as_str()?.into(),
        };
        list.push(Issue { line, key });
    }
    Some(list)
}

async fn diagnostics(
    pool: &Pool,
    src: &Source,
    deadline: Instant,
    since: Option<u64>,
) -> Option<Vec<Issue>> {
    let params = json!({"textDocument":{"uri":src.uri}});
    let budget = deadline.checked_duration_since(Instant::now())?;
    let mut query = src.query("textDocument/diagnostic", params, Some(budget));
    query.fresh_diagnostics = true;
    query.diagnostics_since = since;
    // Let the broker cancel and close temporary documents before returning.
    let (data, _) = pool.request(query).await.ok()?;
    issues(&data)
}

// The editor may acknowledge applyEdit before its didChange arrives.
async fn expected_source(
    pool: &Pool,
    group: u64,
    path: &Path,
    expected: &str,
    deadline: Instant,
    wait_for_change: bool,
) -> Option<Source> {
    let read = async {
        loop {
            let src = pool.source_in_group(path, group).await.ok()?;
            if *src.text == expected {
                return Some(src);
            }
            if !wait_for_change {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    };
    tokio::time::timeout_at(deadline.into(), read).await.ok()?
}

// Ask before the edit, while even a method about to be renamed still resolves.
// References include bound values, which call hierarchy alone can miss.
async fn dependents(
    pool: &Pool,
    source: &Source,
    position: &Value,
    deadline: Instant,
) -> Vec<PathBuf> {
    let params = json!({"textDocument":{"uri":source.uri},"position":position,
        "context":{"includeDeclaration":false}});
    let remaining = deadline.saturating_duration_since(Instant::now());
    let Ok(data) = source
        .request_with_timeout(pool, "textDocument/references", params, Some(remaining))
        .await
    else {
        return vec![];
    };
    // Canonicalize aliases before counting and limiting the sample. Keep
    // filesystem work for large reference sets off the broker event loop.
    let (root, edited) = (pool.root.clone(), source.uri.clone());
    tokio::task::spawn_blocking(move || {
        let mut paths = std::collections::BTreeMap::new();
        let mut seen = std::collections::HashSet::new();
        for row in crate::tools::items(&data) {
            if Instant::now() >= deadline {
                break;
            }
            let Some(raw) = row["uri"].as_str() else {
                continue;
            };
            if !seen.insert(raw) {
                continue;
            }
            let uri = uri_key(raw);
            if uri != edited
                && let Ok(path) = uri_path(&root, &uri)
            {
                paths.insert(uri, path);
            }
        }
        paths.into_values().collect()
    })
    .await
    .unwrap_or_default()
}

impl Feedback {
    pub async fn capture(pool: &Pool, plan: &Plan) -> Self {
        let mut files = vec![];
        let mut tasks = JoinSet::new();
        let mut budget = MAX_SOURCE_BYTES as usize;
        let deadline = Instant::now() + BEFORE;
        let primary = |c: &&crate::edits::Change| c.uri == plan.source.uri;
        let changes = plan
            .changes
            .iter()
            .filter(primary)
            .chain(plan.changes.iter().filter(|c| !primary(c)));
        for c in changes.take(FILES) {
            let size = c.before.len().max(c.after.len());
            if size > budget {
                continue;
            }
            budget -= size;
            let index = files.len();
            files.push(Target {
                path: c.path.clone(),
                label: display_path(&pool.root, &c.uri),
                expected: c.after.clone(),
                baseline: None,
            });
            let pool = pool.clone();
            if c.uri == plan.source.uri {
                let src = plan.source.clone();
                tasks.spawn(async move { (index, diagnostics(&pool, &src, deadline, None).await) });
            } else {
                let (group, path, before) = (plan.source.group, c.path.clone(), c.before.clone());
                tasks.spawn(async move {
                    let src = expected_source(&pool, group, &path, &before, deadline, false).await;
                    let result = match src {
                        Some(src) => diagnostics(&pool, &src, deadline, None).await,
                        None => None,
                    };
                    (index, result)
                });
            }
        }
        let sampled_changes = files.len();
        let signature = matches!(&plan.kind, Kind::Signature(_));
        let callers = if let Kind::Signature(Some(position)) = &plan.kind {
            dependents(pool, &plan.source, position, deadline).await
        } else {
            vec![]
        };
        let dependents = callers.len();
        // Keep a target even if its own baseline times out. All diagnostics
        // run concurrently under the original pre-edit deadline.
        for path in callers.into_iter().take(2) {
            let read = pool.source_in_group(&path, plan.source.group);
            let Ok(Ok(src)) = tokio::time::timeout_at(deadline.into(), read).await else {
                continue;
            };
            if src.text.len() > budget {
                continue;
            }
            budget -= src.text.len();
            let index = files.len();
            files.push(Target {
                path,
                label: display_path(&pool.root, &src.uri),
                expected: (*src.text).clone(),
                baseline: None,
            });
            let pool = pool.clone();
            tasks.spawn(async move { (index, diagnostics(&pool, &src, deadline, None).await) });
        }
        while let Some(task) = tasks.join_next().await {
            if let Ok((i, baseline)) = task {
                files[i].baseline = baseline;
            }
        }
        Self {
            sampled_changes,
            signature,
            dependents,
            group: plan.source.group,
            files,
            total: plan.changes.len(),
        }
    }

    pub async fn finish(mut self, pool: &Pool) -> Value {
        let mut tasks = JoinSet::new();
        let mut results: Vec<_> = self.files.iter().map(|_| None).collect();
        let deadline = Instant::now() + AFTER;
        let split = self.sampled_changes;
        let mut observed = None;
        for (i, file) in self.files.iter_mut().enumerate() {
            let pool = pool.clone();
            let group = self.group;
            let path = std::mem::take(&mut file.path);
            let expected = std::mem::take(&mut file.expected);
            // Only signature replacements have callers. Their sole edit must
            // be visible before checking even a closed, unchanged caller.
            if i == 0 && self.signature && self.dependents > 0 {
                if split == 0 {
                    break;
                }
                let Some(src) =
                    expected_source(&pool, group, &path, &expected, deadline, true).await
                else {
                    break;
                };
                observed = Some(src.revision);
                tasks.spawn(async move { (i, diagnostics(&pool, &src, deadline, None).await) });
                continue;
            }
            let changed = i < split;
            let since = if changed { None } else { observed };
            tasks.spawn(async move {
                let src = expected_source(&pool, group, &path, &expected, deadline, changed).await;
                let result = match src {
                    Some(src) => diagnostics(&pool, &src, deadline, since).await,
                    None => None,
                };
                (i, result)
            });
        }
        while let Some(task) = tasks.join_next().await {
            if let Ok((i, current)) = task {
                results[i] = current;
            }
        }
        let other_files = self.files.split_off(split);
        let other_results = results.split_off(split);
        let mut info = report(self.total, self.files, results);
        if self.signature {
            info["check_callers"] = json!(true);
            if self.dependents > 0 {
                info["callers"] = report(self.dependents, other_files, other_results);
            }
        }
        info
    }
}

// Match unchanged locations first. Otherwise a new copy of an error above
// its original occurrence would be reported on the old line.
fn delta(before: &[Issue], mut after: Vec<Issue>) -> Vec<Issue> {
    fn consume(count: Option<&mut usize>) -> bool {
        if let Some(n) = count
            && *n > 0
        {
            *n -= 1;
            return true;
        }
        false
    }
    let mut exact = HashMap::new();
    for issue in before {
        *exact.entry(issue).or_default() += 1;
    }
    after.retain(|issue| !consume(exact.get_mut(issue)));
    let mut moved = HashMap::new();
    for (issue, count) in exact {
        if count > 0 {
            *moved.entry(&issue.key).or_default() += count;
        }
    }
    after.retain(|issue| !consume(moved.get_mut(&issue.key)));
    after
}

fn report(total: usize, mut files: Vec<Target>, results: Vec<Option<Vec<Issue>>>) -> Value {
    let mut checked = 0;
    let mut added = vec![];
    let mut current = vec![];
    for (file, after) in files.iter_mut().zip(results) {
        let Some(after) = after else { continue };
        let (output, rows) = if let Some(before) = file.baseline.take() {
            checked += 1;
            (&mut added, delta(&before, after))
        } else {
            (&mut current, after)
        };
        output.extend(rows.into_iter().map(|issue| (issue, &file.label)));
    }
    let mut info = json!({"checked":checked});
    if total > checked {
        info["unchecked"] = json!(total - checked);
    }
    let mut remaining = MESSAGES;
    let mut omitted = 0;
    for (key, mut list) in [("new", added), ("current", current)] {
        list.sort_by_key(|(i, _)| (i.key.severity != 1, i.line));
        let rows: Vec<_> = list
            .iter()
            .take(remaining)
            .map(|(i, path)| {
                let level = match i.key.severity {
                    1 => "error",
                    2 => "warning",
                    _ => "diagnostic",
                };
                let mut chars = i.key.message.chars();
                let mut msg: String = chars.by_ref().take(180).collect();
                if chars.next().is_some() {
                    msg.push('…');
                }
                format!("{path}:{} {level} {msg}", i.line)
            })
            .collect();
        omitted += list.len() - rows.len();
        remaining -= rows.len();
        if !rows.is_empty() {
            info[key] = json!(rows);
        }
    }
    if omitted > 0 {
        info["omitted"] = json!(omitted);
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(line: u64, severity: u64, msg: &str) -> Value {
        json!({"range":{"start":{"line":line}},"severity":severity,"message":msg})
    }

    #[test]
    fn shifted_and_duplicate_messages() {
        let old = issues(&json!({"items":[row(8, 1, "same"),row(9, 2, "shifted")]})).unwrap();
        let new = issues(&json!([
            row(0, 3, "info"),
            row(1, 4, "hint"),
            row(2, 1, "same"),
            row(8, 1, "same"),
            row(10, 2, "shifted"),
            row(11, 1, "shifted")
        ]))
        .unwrap();
        let lines: Vec<_> = delta(&old, new).into_iter().map(|d| d.line).collect();
        assert_eq!(lines, [3, 12]);
        assert!(issues(&json!({"kind":"unchanged"})).is_none());
        assert!(issues(&json!([{"message":"no location"}])).is_none());
    }

    #[test]
    fn global_sample_limit_and_partial_coverage() {
        let target = |baseline| Target {
            path: "a.rs".into(),
            label: "a.rs".into(),
            expected: String::new(),
            baseline,
        };
        let warnings: Vec<_> = (0..8).map(|i| row(i, 2, "unconfirmed")).collect();
        let new = issues(&json!([row(10, 1, &"🦀".repeat(181))]));
        let result = report(
            3,
            vec![target(None), target(Some(vec![]))],
            vec![issues(&json!(warnings)), new],
        );
        assert_eq!(result["checked"], 1);
        assert_eq!(result["unchecked"], 2);
        assert_eq!(
            result["new"][0],
            format!("a.rs:11 error {}…", "🦀".repeat(180))
        );
        assert_eq!(result["current"].as_array().unwrap().len(), 5);
        assert_eq!(result["omitted"], 3);
    }
}
