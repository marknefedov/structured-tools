"""Execute a contiguous range in the preregistered order. Refuse duplicates."""
import argparse
import hashlib
import subprocess as sp
import sys
from pathlib import Path

from plan import HERE, schedule

FROZEN = "fdbfa3bebce52bfe11e242631a2484e4c6c00e50fd30617173f062453f8d590b"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("first", type=int, choices=range(1, 25))
    parser.add_argument("last", type=int, choices=range(1, 25))
    args = parser.parse_args()
    if args.first > args.last or args.first <= 12 < args.last:
        parser.error("choose a range inside one arm")
    plan = sp.check_output([sys.executable, "-B", HERE / "plan.py"])
    if hashlib.sha256(plan).hexdigest() != FROZEN:
        raise RuntimeError("plan has changed")
    for number, row in enumerate(schedule(), 1):
        if number > args.last:
            break
        dest = args.output / row["id"]
        if number < args.first:
            if not (dest / "session.json").exists():
                raise RuntimeError(f"missing prior result: {row['id']}")
            continue
        if dest.exists():
            raise RuntimeError(f"already attempted: {row['id']}")
        sp.run([sys.executable, "-B", HERE / "session.py", args.fixtures, args.output, row["id"]],
               check=True)


if __name__ == "__main__":
    main()
