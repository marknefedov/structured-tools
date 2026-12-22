"""Audit bc7428f display order and compare the separately captured -l order."""
import argparse
from collections import Counter
import csv
import json
from pathlib import Path
import re
import sys

from retrieve import checked_inputs
from score_retrieval import line_rankings

HINT = "(st show -s NAME... prints any of these)"


def displayed(stdout):
    """Read production names in display order. Ignore tests and expanded code."""
    rows = []
    for line in stdout.splitlines():
        if line in ("tests:", HINT):
            break
        path, sep, labels = line.partition(": ")
        if not path or not sep:
            raise ValueError(f"unrecognized group {line!r}")
        for label in labels.split(", "):
            match = re.fullmatch(r".+ (\d+)(?:-(\d+))?", label)
            if not match:
                raise ValueError(f"unrecognized name {label!r}")
            lo, hi = match.groups()
            rows.append((path, int(lo), int(hi or lo)))
    if len(rows) > 40:
        raise ValueError("too many results")
    return rows


def score(targets, default, listing):
    truth = {(f, lo, hi) for f, name, lo, hi in targets}
    if not truth or len(truth) != len(targets):
        raise ValueError("missing or ambiguous targets")
    shown = [] if default["exit"] else displayed(default["stdout"])
    # bc7428f prints no tests separator in -l mode. Every measured default
    # list filled all 40 production places. Verify this before taking 30.
    ranked = []
    if not listing["exit"] and not default["exit"]:
        if len(shown) != 40:
            raise ValueError("need a separate check for short production lists")
        ranked = line_rankings("\n".join(listing["stdout"].splitlines()[:30]))
        if len(ranked) != 30 or Counter(ranked) - Counter(shown):
            raise ValueError("listing does not match the grouped results")

    def hit(rows, k):
        return len(truth.intersection(rows[:k]))

    return dict(targets=len(truth), hits4=hit(shown, 4), hits16=hit(shown, 16),
                hits40=hit(shown, 40), first=next((i for i, t in enumerate(shown, 1)
                                                   if t in truth), ""),
                ranked4=hit(ranked, 4), ranked16=hit(ranked, 16),
                reordered4=int(Counter(shown[:4]) != Counter(ranked[:4])),
                reordered16=int(Counter(shown[:16]) != Counter(ranked[:16])),
                ranks=len(shown), exit=default["exit"], line_exit=listing["exit"],
                stderr=int(bool(default["stderr"])), line_stderr=int(bool(listing["stderr"])),
                seconds=round(default["seconds"], 4), line_seconds=round(listing["seconds"], 4))


def evaluate(inputs, logs, lines):
    seen, builds = set(), set()
    for repo, queries in inputs.items():
        numbers = Counter()
        for row in sorted(queries, key=lambda r: r["sha"]):
            sha, split = row["sha"], row["split"]
            if sha in seen:
                raise ValueError("duplicate query")
            seen.add(sha)
            results = []
            for folder, flag in ((logs, False), (lines, True)):
                result = json.loads((folder / (sha + ".json")).read_bytes())
                if (repo, sha, split, flag) != (result["repo"], result["sha"],
                                                result["split"], result["lines"]):
                    raise ValueError("mismatched capture")
                builds.add(result["binary"])
                results.append(result)
            numbers[split] += 1
            yield dict(repo=repo, split=split, ordinal=numbers[split],
                       **score(row["targets"], *results))
    if len(builds) != 1 or any(seen != {p.stem for p in d.glob("*.json")} for d in (logs, lines)):
        raise ValueError("mixed builds or unexpected logs")
    print("Binary SHA-256", builds.pop(), file=sys.stderr)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("keys", "checkouts", "logs", "lines"):
        p.add_argument(name, type=Path)
    args = p.parse_args()
    rows = list(evaluate(checked_inputs(args.keys, args.checkouts), args.logs, args.lines))
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0].keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
