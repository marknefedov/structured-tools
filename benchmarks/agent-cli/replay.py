"""Replay a fixed list of read requests on clean pinned checkouts."""

import argparse
import csv
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from statistics import median

import tiktoken

HERE = Path(__file__).resolve().parent


def replay(writer, query, repo, commands, codec):
    project, path, *names = query
    for label, binary, command, flags in commands:
        durations = []
        argv = [binary, command, path, *names, *(flags if names else [])]
        for _ in range(3):
            start = time.perf_counter()
            result = subprocess.run(argv, cwd=repo, capture_output=True, timeout=90)
            durations.append(1000 * (time.perf_counter() - start))
        data = (result.stdout + result.stderr).decode()
        writer.writerow([
            project, path, " ".join(names), label, result.returncode,
            len(codec.encode_ordinary(data)), round(median(durations), 3),
            int("bytes omitted" in data), result.stderr.decode().split("\n")[0][:140],
        ])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sources", type=Path)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()
    codec = tiktoken.get_encoding("o200k_base")
    os.environ.update(GOPROXY="off", GOMAXPROCS="2", GOWORK="off", STRUCTURED_TOOLS_KEEP_WARM_SECS="120")
    queries = json.loads((HERE / "queries.json").read_text())
    pins = json.loads((HERE / "revisions.json").read_text())
    for project in sorted({q[0] for q in queries}):
        git = ["git", "-C", args.sources / project]
        head = subprocess.check_output([*git, "rev-parse", "HEAD"]).decode().strip()
        if head != pins[project]["commit"] or subprocess.check_output([*git, "status", "--porcelain"]):
            raise SystemExit(f"Expected clean checkout of {project} at {pins[project]['commit']}")
    commands = [
        ("peek", args.after.resolve(), "peek", []),
        ("full", args.after.resolve(), "peek", ["--full"]),
        ("read", args.before.resolve(), "read", []),
    ]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["project", "path", "names", "command", "code", "tokens", "median_ms", "clipped", "error"])
    for query in queries:
        replay(writer, query, args.sources / query[0], commands, codec)


if __name__ == "__main__":
    main()
