"""Reconcile hand-coded purposes with private commands and adjacent results."""
import argparse
from collections import Counter
import csv
import json
from pathlib import Path
from statistics import mean

from plan import schedule


# One field per Bash call. Each tuple contains all four runs for a task.
# D = declaration, R = source read, U = usage search, M = internal enumeration
# E = source edit, T = test run, V = AST verification, - = other
CODES = {
    # (baseline repeat 1, baseline repeat 2, listed repeat 1, listed repeat 2)
    "B1": ("DU U ME U ET EMV", "DU RU ME - ET MV EMV",
           "DU U ME T E ET", "DU RU ME T E EMTV"),
    "B2": ("R ET T", "R ET T", "R ET T", "R ET T"),
    "B3": ("DRU U ET T T", "DRU RU ET T T", "DRU U ET T", "DRU RU ET T"),
    "B4": ("DU RU RU DR ET ET", "DU DRU DRU R ET ET",
           "DU DRU DRU R ET T", "DU RU DR ET R ET"),
    "B5": ("DU R R R UEMT", "DU R R R EMT", "DU R R R EMT", "DU R R REMT -"),
    "B6": ("R ET -", "R ET -", "R ET ET", "R ET -"),
}


def annotated(root, row):
    slot = (2 if row["arm"] == "optional" else 0) + row["repeat"] - 1
    codes = CODES[row["task"]][slot].split()
    path = root / row["id"] / "events.jsonl"
    events = [json.loads(s)["event"] for s in path.read_text().splitlines()]
    calls = [e["params"]["item"] for e in events if e.get("method") == "item/completed"
             and e["params"]["item"]["type"] == "dynamicToolCall"]
    if len(calls) != len(codes) or len({c["id"] for c in calls}) != len(calls):
        raise ValueError(f"{path} changed")
    prev = None
    for i, (call, code) in enumerate(zip(calls, codes, strict=True), 1):
        command = call["arguments"]["command"]
        same = bool(prev and prev["arguments"]["command"] == command)
        repeated = bool(prev and prev["contentItems"] == call["contentItems"])
        if call["tool"] != "bash" or not set(code) <= set("DRUMETV-"):
            raise ValueError((path, i))
        chars = sum(len(item.get("text", "")) for item in call["contentItems"])
        yield dict(id=row["id"], call=i, codes=code, failed=int(not call["success"]), chars=chars,
                   same_command=int(same), same_result=int(repeated))
        prev = call


def summarize(rows):
    counts = Counter()
    first = {}
    for row in rows:
        counts.update(row["codes"])
        counts["calls"] += 1
        for key in ("failed", "same_command", "same_result"):
            counts[key] += row[key]
        counts["chars"] += row["chars"]
        counts["repeat_chars"] += row["chars"] * row["same_result"]
        if row["call"] == 1:
            first[row["id"]] = set(row["codes"])
        if row["call"] == 2:
            start = first[row["id"]]
            if {"D", "U"} <= start:
                counts["lookup_then_read" if "R" in row["codes"] else "lookup_then_search"] += 1
            if start == {"R"} and {"E", "T"} <= set(row["codes"]):
                counts["read_then_edit_and_test"] += 1
        for label, flags in (("edits_with_tests", "ET"), ("searches_with_reads", "DR")):
            counts[label] += int(set(flags) <= set(row["codes"]))
        counts["all_user_searches"] += int(bool(set("UM") & set(row["codes"])))
        counts["test_or_ast"] += int(bool(set("TV") & set(row["codes"])))
        counts["navigation"] += int(bool(set("DRU") & set(row["codes"])))
    print(dict(sorted(counts.items())))


def describe_tokens(path):
    with path.open(newline="") as stream:
        rows = list(csv.DictReader(stream))
    x = [int(r["bash"]) for r in rows]
    for metric in ("tokens", "cached", "uncached_plus_output"):
        y = [int(r[metric]) if metric in r else int(r["tokens"]) - int(r["cached"]) for r in rows]
        mx, my = mean(x), mean(y)
        slope = sum((a - mx) * (b - my) for a, b in zip(x, y)) / sum((a - mx)**2 for a in x)
        intercept = my - slope * mx
        residual = sum((b - intercept - slope * a)**2 for a, b in zip(x, y))
        print(metric, "intercept", intercept, "slope", slope,
              "R²", 1 - residual / sum((b - my)**2 for b in y))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("root", type=Path)
    p.add_argument("output", type=Path)
    args = p.parse_args()
    rows = [r for s in schedule() for r in annotated(args.root, s)]
    for arm in ("baseline", "optional", ""):
        print(arm or "both", end=" ")
        summarize([r for r in rows if r["id"].startswith(arm)])
    describe_tokens(Path(__file__).parent / "results/runs.csv")
    with args.output.open("x", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
