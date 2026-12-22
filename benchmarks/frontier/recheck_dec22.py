"""Read the pinned 22 December Forge/T3 Code CSV on stdin and audit all rows."""
import csv
import hashlib
import io
import json
import sys

from frozen_round import BUILD, PHASES, audit, exact

DIGEST = "5bb6851ca84b49b256429e2d2a4926f36e0f38263fcad29d8d46e98afc3aa882"
LABELS = {
    ("baseline 1", "without"): "early",
    ("development", "with"): "development",
    ("test", "with"): "frozen",
    ("test", "without"): "late",
}


def recheck(data):
    if hashlib.sha256(data).hexdigest() != DIGEST:
        raise ValueError("use the original CSV bytes from bd39916")
    source = csv.DictReader(io.StringIO(data.decode("utf-8"), newline=""))
    records = []
    for order, row in enumerate(source, 1):
        phase = LABELS[row["phase"], row["arm"]]
        build = row["build"] or "-"
        if phase == "frozen" and build == BUILD[:7]:
            build = BUILD
        records.append(dict(
            task=row["task"], commit=row["commit"], phase=phase, build=build,
            run=row["run"], order=order, outcome=row["pass"], tokens=row["tokens"],
            calls=row["calls"], seconds=row["seconds"], st_calls=int(row["st_calls"]),
            used=str(int(int(row["st_calls"]) > 0)), interruption=row["note"] or "unreported",
        ))
    if {r["run"] for r in records} != {f"n{i:02}" for i in range(1, 25)}:
        raise ValueError("unexpected run IDs")
    if len({(r["task"], r["commit"]) for r in records}) != 6:
        raise ValueError("inconsistent task revisions")
    report = audit(records)
    by_phase = {}
    for phase in PHASES:
        rows = [r for r in records if r["phase"] == phase]
        by_phase[phase] = {r["task"]: r for r in rows}
        for field in ("seconds", "st_calls"):
            report["phases"][phase][field] = sum(int(r[field]) for r in rows)

    # Additional diagnostics after the planned comparison.
    groups = [tuple(int(by_phase[p][task]["seconds"]) for p in ("frozen", "early", "late"))
              for task in by_phase["frozen"]]
    report["seconds"] = dict(both=exact(groups),
                             late_only=exact([(f, late) for f, _, late in groups]))
    report["token_differences"] = {
        task: int(row["tokens"]) - sum(int(by_phase[p][task]["tokens"])
                                      for p in ("early", "late")) / 2
        for task, row in by_phase["frozen"].items()
    }
    return report


if __name__ == "__main__":
    print(json.dumps(recheck(sys.stdin.buffer.read()), indent=2))
