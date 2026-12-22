"""Cross-check wrapper counts against tool events without publishing source or logs."""
import argparse
import csv
import json
from pathlib import Path
import re

from plan import schedule


def audit(root, row):
    folder = root / row["id"]
    session = json.loads((folder / "session.json").read_text())
    events = [json.loads(line)["event"] for line in (folder / "events.jsonl").read_text().splitlines()]
    commands = [event["params"]["arguments"]["command"] for event in events
                if event.get("method") == "item/tool/call"]
    calls = [e["params"]["item"] for e in events if e.get("method") == "item/completed"
             and e["params"]["item"]["type"] == "dynamicToolCall"]
    if len(calls) != len(commands) or len(calls) != session["bash"]:
        raise ValueError(f"incomplete command events in {folder}")
    first = next(event["params"]["tokenUsage"]["last"]["inputTokens"] for event in events
                 if event.get("method") == "thread/tokenUsage/updated")
    return dict(id=row["id"], first_input=first, bash=len(calls),
                nonzero_exit=sum(not call["success"] for call in calls),
                inline_python=any(re.search(r"\bpython3? +(?:-B +)?- *<<", c) for c in commands),
                ripgrep_mention=any(re.search(r"\brg\b", c) for c in commands),
                st_mention=any(re.search(r"(?<![\w.-])st(?![\w.-])", c) for c in commands),
                st_calls=session["invocations"])


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("root", type=Path)
    p.add_argument("output", type=Path)
    args = p.parse_args()
    rows = [audit(args.root, r) for r in schedule()]
    with args.output.open("x", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
