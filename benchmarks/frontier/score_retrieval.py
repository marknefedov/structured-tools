"""Score find reports against independently frozen declaration spans."""
import argparse
from collections import Counter
import csv
import json
from pathlib import Path
import re
import sys

from retrieve import checked_inputs

# Results contain numbered snippets in the first section and signatures in
# "also:". Neither the snippet nor the signature establishes an identity.
HEADER = re.compile(r"([^:\t]+):(\d+)-(\d+) .*")


def rankings(stdout):
    rows = []
    section = "body"
    for line in stdout.split("\n"):
        if line == "tests:":
            break
        if line == "also:":
            section = "also"
            continue
        if not line or (section == "body" and (line == "…" or re.match(r"^\d+\t", line))):
            continue
        if line.startswith("  ") != (section == "also"):
            raise ValueError(f"unrecognized result: {line!r}")
        match = HEADER.fullmatch(line.removeprefix("  "))
        if not match:
            raise ValueError(f"unrecognized result: {line!r}")
        path, first, last = match.groups()
        rows.append((path, int(first), int(last)))
    if len(rows) > 16:
        raise ValueError("unexpected number of production results")
    return rows


def line_rankings(stdout):
    """The 1d14d2f -l listing has up to 30 production rows, then tests."""
    rows = []
    for line in stdout.splitlines():
        if line == "tests:":
            break
        match = HEADER.fullmatch(line)
        if not match or line.startswith(" "):
            raise ValueError(f"unrecognized listing: {line!r}")
        path, first, last = match.groups()
        rows.append((path, int(first), int(last)))
    if len(rows) > 30:
        raise ValueError("unexpected number of production results")
    return rows


def score(targets, result):
    truth = {(f, lo, hi) for f, name, lo, hi in targets}
    if not truth or len(truth) != len(targets):
        raise ValueError("missing or ambiguous targets")
    parse = line_rankings if result.get("lines") else rankings
    rows = [] if result["exit"] else parse(result["stdout"])[:16]
    hits = [i for i, row in enumerate(rows, 1) if row in truth]
    files = {f for f, lo, hi in truth}
    return dict(targets=len(truth), hits4=len(truth.intersection(rows[:4])),
                hits16=len(truth.intersection(rows)), first=hits[0] if hits else "",
                file4=int(any(f in files for f, lo, hi in rows[:4])), ranks=len(rows),
                exit=result["exit"], stderr=int(bool(result["stderr"])),
                seconds=round(result["seconds"], 4))


def evaluate(inputs, logs):
    seen = set()
    builds = set()
    for repo, queries in inputs.items():
        numbers = Counter()
        for row in sorted(queries, key=lambda r: r["sha"]):
            sha, split = row["sha"], row["split"]
            result = json.loads((logs / (sha + ".json")).read_bytes())
            if sha in seen or (repo, sha, split) != (result["repo"], result["sha"], result["split"]):
                raise ValueError(f"mismatched or duplicate log: {sha}")
            seen.add(sha)
            builds.add((result["binary"], result.get("lines", False)))
            numbers[split] += 1
            yield dict(repo=repo, split=split, ordinal=numbers[split],
                       **score(row["targets"], result))
    if seen != {p.stem for p in logs.glob("*.json")} or len(builds) != 1:
        raise ValueError("extra logs, mixed builds or mixed output modes")
    digest, lines = builds.pop()
    print("Binary SHA-256", digest, "find -l" if lines else "find", file=sys.stderr)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("keys", "checkouts", "logs"):
        p.add_argument(name, type=Path)
    args = p.parse_args()
    rows = list(evaluate(checked_inputs(args.keys, args.checkouts), args.logs))
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0].keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
