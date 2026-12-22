"""Independent exact analysis of the aeedfee two-per-arm trial.

Input uses canonical arm names without/with and full commit hashes.
No rows may be filtered by success, adoption or interruptions.
"""
import argparse
from collections import Counter, defaultdict
import csv
from fractions import Fraction
from itertools import combinations
import json
from pathlib import Path

BUILD = "aeedfee634011b2cc35506692206de2257fcaf5f"
ARMS = ("without", "with")
MISSING = {"", "unknown", "NA", "-"}
METRICS = ("tokens", "calls", "seconds", "pass")


def number(value, metric):
    if value in MISSING:
        return None
    if metric != "seconds" and (not value.isascii() or not value.isdecimal()):
        raise ValueError(f"{metric}: expected a nonnegative integer")
    n = Fraction(value)
    if n < 0 or (metric == "pass" and n not in (0, 1)):
        raise ValueError(f"invalid {metric}")
    return n if metric == "seconds" else int(n)


def exact(groups):
    """First two values in each tuple were assigned to the listed arm."""
    if len(groups) != 6 or any(len(row) != 4 for row in groups):
        raise ValueError("expected six groups of four")
    # Use twice the difference between arm means, keeping ties exact.
    observed = sum(sum(row[:2]) - sum(row[2:]) for row in groups)
    dist = Counter({0: 1})
    for row in groups:
        offsets = Counter(2 * sum(pair) - sum(row)
                          for pair in combinations(row, 2))
        updated = Counter()
        for a, count in dist.items():
            for b, weight in offsets.items():
                updated[a + b] += count * weight
        dist = updated
    total = sum(dist.values())
    if total != 6**6:
        raise AssertionError("incorrect assignment count")
    extreme = sum(count for score, count in dist.items()
                  if abs(score) >= abs(observed))
    without = sum(sum(r[2:]) for r in groups)
    with_tool = sum(sum(r[:2]) for r in groups)
    differences = [sum(r[:2]) - sum(r[2:]) for r in groups]
    return dict(mean_without=float(without / 12),
                mean_with=float(with_tool / 12),
                mean_difference=float(observed / 12),
                percent=float(100 * observed / without) if without else None,
                lower=sum(x < 0 for x in differences),
                equal=sum(x == 0 for x in differences),
                higher=sum(x > 0 for x in differences),
                extreme=extreme, assignments=total, p_two_sided=extreme / total)


def audit(records):
    tasks = defaultdict(lambda: defaultdict(list))
    orders = set()
    for r in records:
        if not r["task"] or r["arm"] not in ARMS:
            raise ValueError("empty task or invalid arm")
        order = number(r["order"], "order")
        if order is None or order in orders:
            raise ValueError("missing/duplicated run order")
        orders.add(order)
        expect = BUILD if r["arm"] == "with" else "-"
        if r["build"] != expect:
            raise ValueError("unexpected build or control")
        for key in (*METRICS, "st_calls"):
            number(r[key], key)
        if r["arm"] == "without" and number(r["st_calls"], "st_calls") not in (0, None):
            raise ValueError("tool called in control")
        tasks[r["task"]][r["arm"]].append(r)
    if len(tasks) != 6 or orders != set(range(1, 25)) or any(
        set(arms) != set(ARMS) or any(len(arms[a]) != 2 for a in ARMS)
        for arms in tasks.values()
    ):
        raise ValueError("expected all 24 attempts with two per arm per task")

    summary = {}
    for arm in ARMS:
        rows = [r for r in records if r["arm"] == arm]
        # Unknown adoption and pass values remain separately accounted.
        summary[arm] = dict(attempts=len(rows),
                            outcomes=Counter(r["pass"] for r in rows),
                            adoption=Counter("unknown" if (n := number(r["st_calls"], "st_calls")) is None
                                             else "used" if n else "unused" for r in rows),
                            notes=Counter(r["note"] for r in rows))
        for metric in (*METRICS, "st_calls"):
            values = [number(r[metric], metric) for r in rows]
            known = [x for x in values if x is not None]
            summary[arm][metric] = dict(known=len(known),
                                        missing=len(rows) - len(known),
                                        total=float(sum(known)) if known else None)

    comparisons = {}
    for metric in METRICS:
        missing = [r["order"] for r in records if number(r[metric], metric) is None]
        if missing:
            comparisons[metric] = dict(unavailable=True, missing_orders=missing)
            continue
        groups = [tuple(number(r[metric], metric) for arm in ("with", "without")
                        for r in arms[arm]) for arms in tasks.values()]
        comparisons[metric] = exact(groups)
    return dict(build=BUILD, arms=summary, comparisons=comparisons, attempts=records)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("rows", type=Path)
    with p.parse_args().rows.open(newline="") as stream:
        print(json.dumps(audit(list(csv.DictReader(stream))), indent=2))
