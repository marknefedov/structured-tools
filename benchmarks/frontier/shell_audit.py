"""Audit the completed pilot from private events and final Git patches, offline."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
from statistics import median
import subprocess as sp

from actions import annotated
from plan import TASKS, schedule


def audit(root, row):
    folder = root / row["id"]

    def git(*args):
        return sp.check_output(["git", "--no-optional-locks", *args], cwd=folder / "checkout")

    patch = (folder / "answer.patch").read_bytes()
    if (git("rev-parse", "HEAD").decode().strip() != row["checkout"]["sha"]
            or git("diff", "--binary", "--no-ext-diff", "HEAD") != patch
            or git("ls-files", "-zo", "--exclude-standard")
            or json.loads((folder / "row.json").read_text()) != row):
        raise ValueError(f"{row['id']}: checkout, patch or plan changed")
    files = set(git("diff", "--name-only", "-z", "HEAD").decode().split("\0")) - {""}
    # All patches in this pilot modify existing files with simple paths.
    path = None
    removed = []
    for line in patch.decode().splitlines():
        if line.startswith("diff --git "):
            path = None
        elif path is None and line.startswith("--- a/"):
            path = line[6:]
            if path not in files:
                raise ValueError("unexpected path")
        elif path and line.startswith("-") and line[1:].strip():
            removed.append((path, line[1:]))

    records = [json.loads(s) for s in (folder / "events.jsonl").read_text().splitlines()]
    calls = [(r["t"], r["event"]["params"]["item"]) for r in records
             if r["event"].get("method") == "item/completed"
             and r["event"]["params"]["item"]["type"] == "dynamicToolCall"]
    tags = [r["codes"] for r in annotated(root, row)]
    n = next(i for i, t in enumerate(tags) if "E" in t)
    commands = [c["arguments"]["command"] for _, c in calls]
    outputs = ["".join(item["text"] for item in c["contentItems"]) for _, c in calls]
    durations = [c["durationMs"] for _, c in calls]
    session = json.loads((folder / "session.json").read_text())
    if not n or len(calls) != session["bash"] or not files:
        raise ValueError("unexpected session structure")

    def named(text):
        # Exact relative paths, including those followed by sentence punctuation.
        return all(re.search(r"(?<![\w./-])" + re.escape(f) + r"(?![\w/-]|\.\w)", text)
                   for f in files)

    patterns = [re.compile(rf"(?:{re.escape(f)}[:-])?(?:\d+[:-])?{re.escape(text)}")
                for f, text in removed]

    def shown(results):
        # Match a complete source line, optionally after a search location.
        # This is textual overlap. Repeated lines need not identify a location.
        lines = "\n".join(results).splitlines()
        return sum(any(map(pattern.fullmatch, lines)) for pattern in patterns)

    check = TASKS[row["task"]]["check"]
    joined = "\n".join(commands)
    edit = commands[n]
    return dict(sessions=1, files=len(files), single_file=len(files) == 1,
                prompt=named(row["prompt"]), opening_cmd=named(commands[0]),
                opening_output=named(outputs[0]), opening=named(commands[0] + "\n" + outputs[0]),
                removed=len(removed), shown_first=shown(outputs[:1]), shown_before=shown(outputs[:n]),
                calls=len(calls), before=n, first_python="python3" in edit,
                first_ast="ast.walk" in edit, first_subn="re.subn(" in edit,
                first_status="git status" in commands[0],
                first_check=check in edit, suggested=check in joined,
                one_edit=sum("E" in t for t in tags) == 1, assertions="assert " in joined,
                diff="git diff" in joined, failed=sum(not c["success"] for _, c in calls),
                embedded_error=sum(c["success"] and "command not found" in text
                                   for (_, c), text in zip(calls, outputs, strict=True)),
                chars=sum(map(len, outputs)), before_chars=sum(map(len, outputs[:n])),
                first_ms=durations[0], before_ms=sum(durations[:n]), shell_ms=sum(durations),
                test_request_ms=sum(d for d, t in zip(durations, tags, strict=True) if "T" in t),
                followup_ms=round(1000 * (calls[n - 1][0] - calls[0][0])),
                elapsed_ms=round(1000 * session["seconds"]))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("runs", type=Path)
    root = p.parse_args().runs
    rows = [(r["arm"], audit(root, r)) for r in schedule()]
    for group in ("baseline", "optional", "all"):
        data = [d for arm, d in rows if group == "all" or arm == group]
        print(group, {k: sum(d[k] for d in data) for k in data[0]})
        print("Requests before first edit", sorted(Counter(d["before"] for d in data).items()))
        print("Medians in ms", {k: median(d[k] for d in data) for k in data[0] if k.endswith("_ms")})
