"""One offline trial. The participant sees only a disposable batch of checkouts.

This invokes arbitrary Bash without a sandbox. Keep keys, logs and other
trials outside the participant workspace. Only run trusted commands.
"""

import argparse
import json
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import trial

GUIDE = "Optional st impact FILE samples uses and tests of the unstaged edit (+N shows a nearby mention of the result). st read FILE NAME reads a function. st refs FILE NAME --usage finds typed uses."
AUTOMATIC = "Initial diffs include st impact samples. Coverage can be incomplete."
ARMS = ("shell", "optional", "automatic", "listed")


def checked(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate key")
    return obj


def answer(raw, numbers):
    obj = json.loads(raw, object_pairs_hook=checked)
    if not isinstance(obj, dict) or set(obj) != {str(i) for i in numbers}:
        raise ValueError("supply exactly one entry per change")
    for value in obj.values():
        if value is not None and (not isinstance(value, str) or not value.strip()):
            raise ValueError("expected null or a nonempty explanation")
    return obj


def show(numbers, arm):
    ids = " ".join(str(int(n)) for n in numbers)
    extra = ""
    if arm == "automatic":
        extra = 'st impact "$(git diff --name-only)" || echo "Incomplete impact sample"'
    return f"""for i in {ids}; do
    echo "Change $i"
    (cd "$i" && git diff --no-color --no-ext-diff --no-textconv
    {extra}
    )
done
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("arm", choices=ARMS)
    parser.add_argument("action", choices=("show", "run", "answer"))
    parser.add_argument("--binary", type=Path)
    args = parser.parse_args()
    base = args.folder.resolve()
    workspace = base / "src"
    numbers = sorted(int(p.name) for p in workspace.iterdir())
    if not numbers or len(numbers) != 5:
        parser.error("expected a batch of five numbered directories under src")
    log = base / "commands.jsonl"
    reply = base / "answer.json"
    if reply.exists():
        parser.error("trial already complete")
    if (args.action == "show") == log.exists():
        parser.error("show once before running commands or submitting")
    if args.action == "answer":
        result = answer(sys.stdin.read(), numbers)
        with reply.open("x", encoding="utf-8") as file:
            json.dump({"answer": result, "end": time.time()}, file, ensure_ascii=False)
        print("Saved")
        return
    if (args.arm == "shell") != (args.binary is None):
        parser.error("provide a binary only in CLI arms")
    if args.action == "show":
        print(Path(__file__).with_name("prompt.txt").read_text().strip())
        if args.arm in ("optional", "automatic"):
            print(GUIDE)
        if args.arm == "automatic":
            print(AUTOMATIC)
    command = show(numbers, args.arm) if args.action == "show" else sys.stdin.read()
    sys.stdout.write(trial.record(workspace, log, args.binary, command, True))


if __name__ == "__main__":
    main()
