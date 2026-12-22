"""Audit the order of the first four names after file grouping."""
import argparse
from collections import Counter
import csv
import json
from pathlib import Path
import sys

from retrieve import checked_inputs
from score_grouped import displayed, score
from score_retrieval import line_rankings


def production_rows(stdout):
    """The short list in aeedfee marks its test rows with a suffix."""
    production = []
    tests = []
    for line in stdout.splitlines():
        if line.endswith(" [test]"):
            tests += line_rankings(line)
        else:
            if tests:
                raise ValueError("production after tests")
            production += line_rankings(line)
    if len(production) > 30 or len(tests) > 5:
        raise ValueError("unexpected list length")
    return production


def audit(targets, default, listing, previous_default, previous_listing):
    # All attempts are kept in the CSV, including warnings and failures.
    row = score(targets, default, listing)
    if any(v["exit"] for v in (default, listing, previous_default, previous_listing)):
        return dict(row, prefix4="", unchanged_scores="", unchanged_set40="")
    shown = displayed(default["stdout"])
    ranked = production_rows(listing["stdout"])
    old_shown = displayed(previous_default["stdout"])
    old_ranked = line_rankings("\n".join(previous_listing["stdout"].splitlines()[:30]))
    return dict(row, prefix4=int(shown[:4] == ranked[:4]),
                unchanged_scores=int(ranked == old_ranked),
                unchanged_set40=int(Counter(shown) == Counter(old_shown)))


def evaluate(inputs, logs):
    seen, builds = set(), [set() for _ in logs]
    for repo, queries in inputs.items():
        numbers = Counter()
        for row in sorted(queries, key=lambda r: r["sha"]):
            sha, split = row["sha"], row["split"]
            if sha in seen:
                raise ValueError("duplicate query")
            seen.add(sha)
            results = []
            for n, folder in enumerate(logs):
                result = json.loads((folder / (sha + ".json")).read_bytes())
                if (repo, sha, split, bool(n % 2)) != (result["repo"], result["sha"], result["split"], result["lines"]):
                    raise ValueError("mismatched capture")
                builds[n].add(result["binary"])
                results.append(result)
            numbers[split] += 1
            yield dict(repo=repo, split=split, ordinal=numbers[split],
                       **audit(row["targets"], *results))
    if any(seen != {p.stem for p in d.glob("*.json")} for d in logs):
        raise ValueError("unexpected logs")
    if any(len(s) != 1 for s in builds) or builds[0] != builds[1] or builds[2] != builds[3]:
        raise ValueError("mixed builds")
    print("New binary", builds[0].pop(), "previous binary", builds[2].pop(), file=sys.stderr)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("keys", "checkouts"):
        p.add_argument(name, type=Path)
    p.add_argument("logs", nargs=4, type=Path)
    args = p.parse_args()
    rows = list(evaluate(checked_inputs(args.keys, args.checkouts), args.logs))
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0].keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
