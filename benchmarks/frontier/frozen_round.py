"""Recompute the six-task frozen comparison from one row per attempt, offline."""
import argparse
import csv
from collections import Counter, defaultdict
from itertools import product
import json
from pathlib import Path

BUILD = "52d5cdbb154e6c7554f161a781ef29bf54aec75d"
PHASES = ("early", "development", "frozen", "late")


def exact(groups):
    """First in each tuple is observed treatment. Keep multiplicity and ties."""
    # For equal-size groups, multiply each difference by the number of controls.
    # This leaves every comparison integer-exact, including ties on the boundary.
    width = len(groups[0])
    if width not in (2, 3) or any(len(row) != width for row in groups):
        raise ValueError("unbalanced comparison")
    scores = [[width * x - sum(row) for x in row] for row in groups]
    observed = sum(row[0] for row in scores)
    tail = sum(abs(sum(choice)) >= abs(observed) for choice in product(*scores))
    total = width ** len(groups)
    controls = sum(sum(row[1:]) for row in groups)
    return dict(tool_sum=sum(row[0] for row in groups),
                baseline_sum_of_means=controls / (width - 1),
                mean_difference=observed / ((width - 1) * len(groups)),
                percent=100 * observed / controls if controls else None,
                lower=sum(row[0] < 0 for row in scores),
                equal=sum(row[0] == 0 for row in scores),
                higher=sum(row[0] > 0 for row in scores),
                extreme=tail, assignments=total, p_two_sided=tail / total)


def audit(records):
    tasks = defaultdict(dict)
    for r in records:
        task, phase = r["task"], r["phase"]
        if not task or phase not in PHASES or phase in tasks[task]:
            raise ValueError(f"unknown phase or missing/duplicate key: {task} {phase}")
        if phase == "frozen" and r["build"] != BUILD:
            raise ValueError("unexpected frozen build")
        if phase in ("early", "late") and (r["build"] != "-" or r["used"] != "0"):
            raise ValueError("unexpected tool in a control")
        if phase == "development" and r["build"] in ("", "-"):
            raise ValueError("missing development build")
        if not r["outcome"] or r["used"] not in ("0", "1", "unknown"):
            raise ValueError("missing outcome or invalid use field")
        if not r["order"] or not r["interruption"]:
            raise ValueError("record order and interruptions, or mark unknown")
        for key in ("tokens", "calls"):
            if not r[key].isascii() or not r[key].isdecimal():
                raise ValueError(f"need exact {key} for {task} {phase}")
        tasks[task][phase] = r
    if len(tasks) != 6 or any(set(t) != set(PHASES) for t in tasks.values()):
        raise ValueError("expected six tasks and four phases per task")
    counts = {}
    for phase in PHASES:
        rows = [t[phase] for t in tasks.values()]
        counts[phase] = {k: Counter(r[k] for r in rows) for k in
                         ("build", "outcome", "used", "interruption")}
        for key in ("tokens", "calls"):
            counts[phase][key] = sum(int(r[key]) for r in rows)
    checks = {}
    for key in ("tokens", "calls"):
        groups = [tuple(int(t[p][key]) for p in ("frozen", "early", "late"))
                  for t in tasks.values()]
        checks[key] = dict(both=exact(groups),
                           late_only=exact([(f, late) for f, _, late in groups]))
    return dict(phases=counts, comparisons=checks, attempts=records)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("rows", type=Path)
    with p.parse_args().rows.open(newline="") as stream:
        print(json.dumps(audit(list(csv.DictReader(stream))), indent=2))
