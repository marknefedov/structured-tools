"""Recompute review verdicts and summarize recorded trial costs.

A nonempty explanation is a positive verdict. The prose requires separate
manual review. Audit pass flags come from the impact and uint256 graders.
"""

import argparse
import csv
import json
import math
from collections import Counter, defaultdict
from pathlib import Path

import play
import suite

AUDITS = ("uint256", "resource-map", "text-span", "cached-response", "scheduler-heap")
ARMS = ("shell", "listed", "guided", "automatic")
HEADER = (
    "workload,project,group,arm,correct,found,missed,extra,manual_calls,help_calls,"
    "auto_calls,partial,rounds,guide_tokens,command_tokens,output_tokens,total_tokens,"
    "command_seconds,elapsed_seconds"
)
COLUMNS = HEADER.split(",")


def read(path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=play.checked)


def verdicts(answers):
    if not isinstance(answers, dict):
        raise TypeError("expected an object of review batches")
    scores = {}
    for project in suite.PROJECTS:
        cases = read(suite.HERE / project / "cases.json")["cases"]
        if len(cases) != 10 or any(type(c["bug"]) is not bool for c in cases):
            raise ValueError(f"invalid key for {project}")
        for group, numbers in [("1", range(1, 6)), ("2", range(6, 11))]:
            bugs = {str(i) for i in numbers if cases[i - 1]["bug"]}
            for arm in ARMS:
                key = f"{project}-{group}-{arm}"
                reply = play.answer(json.dumps(answers.get(key)), numbers)
                flagged = {i for i, reason in reply.items() if reason is not None}
                errors = bugs ^ flagged
                scores["review", project, group, arm] = (
                    5 - len(errors),
                    len(bugs & flagged),
                    len(bugs - flagged),
                    len(flagged - bugs),
                )
    if len(answers) != len(scores):
        raise ValueError("unexpected review batch")
    return scores


def summarize(answers, stream):
    remaining = verdicts(answers)
    for project in AUDITS:
        for arm in ARMS[:-1]:
            remaining["audit", project, "", arm] = None
    totals = defaultdict(Counter)
    rows = csv.reader(stream, strict=True)
    if next(rows, []) != COLUMNS:
        raise ValueError("unexpected CSV header")
    for row in rows:
        key = tuple(row[:4])
        if key not in remaining or len(row) != len(COLUMNS):
            raise ValueError(f"unexpected, malformed or repeated trial {key}")
        score = remaining.pop(key)
        workload, _, _, arm = key
        values = {}
        for name, value in zip(COLUMNS[4:], row[4:], strict=True):
            if score is None and name in ("found", "missed", "extra"):
                if value:
                    raise ValueError(f"unexpected review count in {key}")
                continue
            number = float(value) if name.endswith("_seconds") else int(value)
            if not math.isfinite(number) or number < 0:
                raise ValueError(f"invalid {name} in {key}")
            values[name] = number
        if (
            (score is not None and tuple(values[k] for k in COLUMNS[4:8]) != score)
            or (score is None and values["correct"] > 1)
            or values["total_tokens"]
            != values["command_tokens"] + values["output_tokens"]
            or not 1 <= values["rounds"] <= play.trial.LIMIT
            or values["auto_calls"] != (5 if arm == "automatic" else 0)
            or values["partial"] > values["auto_calls"]
            or (arm == "shell" and (values["manual_calls"] or values["help_calls"]))
            or values["elapsed_seconds"] < values["command_seconds"]
        ):
            raise ValueError(f"inconsistent trial {key}")
        values.update(runs=1, adopted=int(values["manual_calls"] > 0))
        totals[workload, arm].update(values)
    if remaining:
        raise ValueError(f"missing trials {list(remaining)}")
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", nargs="?", type=Path, default=suite.HERE)
    folder = parser.parse_args().folder
    try:
        with (folder / "trials.csv").open(newline="", encoding="utf-8") as file:
            totals = summarize(read(folder / "answers.json"), file)
    except (
        ValueError,
        KeyError,
        TypeError,
        OSError,
        csv.Error,
        OverflowError,
    ) as error:
        parser.error(str(error))
    print(
        "workload arm correct missed extra adopted automatic partial tokens guide command_s elapsed_s"
    )
    for (workload, arm), s in totals.items():
        count = s["runs"] * (5 if workload == "review" else 1)
        print(
            workload,
            arm,
            f"{s['correct']}/{count}",
            s.get("missed", "-"),
            s.get("extra", "-"),
            f"{s['adopted']}/{s['runs']}",
            s["auto_calls"],
            s["partial"],
            s["total_tokens"],
            s["guide_tokens"],
            f"{s['command_seconds']:.3f}",
            f"{s['elapsed_seconds']:.3f}",
        )


if __name__ == "__main__":
    main()
