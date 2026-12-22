"""Export every attempt in schedule order, keeping task text and raw logs private."""
import argparse
import csv
from collections import Counter
import itertools
import json
from pathlib import Path
from statistics import mean, median

from plan import TASKS, schedule


def load(path):
    return json.loads(path.read_text())


def read(root, expected):
    folder = root / expected["id"]
    row, session, grade = [load(folder / f"{name}.json") for name in ("row", "session", "grade")]
    if row != expected or row["id"] != session["id"]:
        raise ValueError(f"{folder} differs from plan")
    if row["model"] != session["model"] or row["effort"] != session["reasoningEffort"]:
        raise ValueError(f"{folder} has model drift")
    usage = session["usage"] or {}
    events = [json.loads(line)["event"] for line in (folder / "events.jsonl").read_text().splitlines()]
    calls = [e for e in events if e.get("method") == "item/tool/call"]
    if len(calls) != session["bash"]:
        raise ValueError(f"{folder} has incomplete tool accounting")
    tools = Counter(session["other_items"])
    billed = usage.get("totalTokens")
    if billed is not None and billed != usage["inputTokens"] + usage["outputTokens"]:
        raise ValueError(f"{folder} has inconsistent token accounting")
    args = []
    if (folder / "calls.jsonl").exists():
        args = [json.loads(line)["argv"] for line in (folder / "calls.jsonl").read_text().splitlines()]
    if session["invocations"] is not None and len(args) != session["invocations"]:
        raise ValueError(f"{folder} has an inconsistent wrapper log")
    help_count = sum(not a or any(v in ("help", "--help", "-h") for v in a) for a in args)
    reasons = []
    if session["status"] != "completed":
        reasons.append(session["status"])
    if grade["untracked"]:
        reasons.append("untracked")
    reasons.extend(k for k in ("scope", "key", "upstream") if not grade[k])
    return dict(id=row["id"], task=row["task"], repeat=row["repeat"], arm=row["arm"],
                passed=int(grade["pass"]), status=session["status"], failed_checks=" ".join(reasons),
                input=usage.get("inputTokens"), cached=usage.get("cachedInputTokens"),
                output=usage.get("outputTokens"), tokens=billed, seconds=session.get("seconds"),
                bash=len(calls), other=sum(tools.values()), other_types=" ".join(sorted(tools.elements())),
                st=session["invocations"], help_calls=help_count,
                model=session["model"], effort=row["effort"], cli=session["cli"],
                repo=row["checkout"]["repo"], revision=row["checkout"]["sha"],
                prompt_sha256=row["prompt_sha256"], inventory=row["inventory"],
                tool_commit=session.get("tool_sha", ""), binary_sha256=session.get("binary", ""))


def signflip(values):
    actual = abs(sum(values))
    signs = itertools.product((-1, 1), repeat=len(values))
    return sum(abs(sum(s*v for s, v in zip(sign, values))) >= actual - 1e-8
               for sign in signs) / 2**len(values)


def summarize(rows):
    groups = {arm: [r for r in rows if r["arm"] == arm] for arm in ("baseline", "optional")}
    for arm, runs in groups.items():
        if not runs:
            continue
        print(arm, "passes", sum(r["passed"] for r in runs), "/", len(runs))
        print("Adoption", sum(bool(r["st"]) for r in runs), "unknown",
              sum(r["st"] is None for r in runs), "help only",
              sum(bool(r["st"]) and r["help_calls"] == r["st"] for r in runs))
        for key in ("tokens", "input", "cached", "output", "seconds", "bash", "other", "st"):
            values = [r[key] for r in runs if r[key] is not None]
            if values:
                print(key, len(values), "sum", round(sum(values), 3),
                      "mean", round(mean(values), 3), "median", round(median(values), 3))
    if not groups["optional"]:
        return
    pairs = list(zip(groups["baseline"], groups["optional"], strict=True))
    for a, b in pairs:
        for field in ("task", "repeat", "model", "effort", "cli", "prompt_sha256", "revision"):
            if a[field] != b[field]:
                raise ValueError(f"unmatched pair for {field}")
    if len({r["binary_sha256"] for r in groups["optional"]}) != 1:
        raise ValueError("separate tool builds")
    print("Paired outcomes (baseline, optional)", Counter((a["passed"], b["passed"]) for a,b in pairs))
    for subset in ("all", "joint passes"):
        for key in ("passed", "tokens", "seconds", "bash"):
            cases = [(a, b) for a, b in pairs if None not in (a[key], b[key]) and
                     (subset == "all" or (a["passed"] and b["passed"]))]
            if not cases:
                continue
            delta = [b[key] - a[key] for a, b in cases]
            effects = {k: mean(b[key] - a[key] for a, b in cases if a["task"] == k)
                       for k in TASKS if any(a["task"] == k for a, _ in cases)}
            print(subset, key, len(cases), "mean delta", round(mean(delta), 3),
                  "median delta", round(median(delta), 3),
                  "task deltas", {k: round(v, 3) for k, v in effects.items()})
            if len(effects) == len(TASKS):
                loo = [mean(v for k, v in effects.items() if k != exclude) for exclude in effects]
                print("leave one out", round(min(loo), 3), round(max(loo), 3),
                      "two-sided sign flip", signflip(list(effects.values())))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("root", type=Path)
    p.add_argument("csv", type=Path)
    p.add_argument("--baseline-only", action="store_true")
    args = p.parse_args()
    rows = [read(args.root, r) for r in schedule() if not args.baseline_only or r["arm"] == "baseline"]
    summarize(rows)
    with args.csv.open("x", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
