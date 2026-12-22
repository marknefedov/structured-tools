"""Non-model checks of the trial transport, pinned source trees and call log."""
import argparse
import concurrent.futures
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from plan import DATA, HERE, TASKS, schedule


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def session(tools, repo, commands, *options):
    root = tools / repo
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True)
    check(revision.strip() == DATA["repositories"][repo]["sha"], "wrong checkout")
    messages = [("initialize", {"protocolVersion": "2025-06-18"}), ("tools/list", {})]
    messages.extend(("tools/call", {"name": "bash", "arguments": {"command": c}})
                    for c in commands)
    body = "".join(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=p)) + "\n"
                   for i, (method, p) in enumerate(messages))
    result = subprocess.run([sys.executable, HERE / "runner/shell.py", root, tools, *options],
                            input=body, stdout=subprocess.PIPE, text=True, check=True, timeout=300)
    replies = [json.loads(x)["result"] for x in result.stdout.splitlines()]
    check(len(replies) == len(messages), "missing response")
    check([t["name"] for t in replies[1]["tools"]] == ["bash"], "unexpected tool list")
    for item in replies[2:]:
        text = item["content"][0]["text"]
        print(repo, text[:900], flush=True)
        check(not item["isError"], text)


def verify(tools):
    rows = list(schedule())
    check(len(rows) == len({row["id"] for row in rows}) == 24, "invalid schedule")
    for a, b in zip(rows[:12], rows[12:]):
        for key in ("prompt", "prompt_sha256", "checkout", "task", "repeat", "model",
                    "effort", "seconds"):
            check(a[key] == b[key], "unmatched pair")
    setup = """set -eu
test "$PWD" = /repo
test ! -e /workspace
test ! -e /repo/benchmarks/frontier
test ! -w .git
if command -v st; then exit 1; fi
for program in git bash rg python3 gcc go gofmt gopls pyright-langserver; do
    command -v "$program"
done
python3 - <<'PYTHON'
import socket
for domain in (socket.AF_INET, socket.AF_INET6):
    try:
        socket.socket(domain)
    except PermissionError:
        continue
    raise RuntimeError("network socket was available")
PYTHON
git rev-parse HEAD
"""
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        futures = []
        for repo in DATA["repositories"]:
            commands = [setup] + [t["check"] for t in TASKS.values() if t["repository"] == repo]
            futures.append(pool.submit(session, tools, repo, commands))
        for future in futures:
            future.result()
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "calls.jsonl"
        session(tools, "django", ["st one 'two words'", "st three"],
                "--optional", "/usr/bin/true", "--log", path)
        calls = [json.loads(line)["argv"] for line in path.read_text().splitlines()]
        check(calls == [["one", "two words"], ["three"]], "wrapper log mismatch")
    print("Preflight passed. No model was invoked.")


def live_check(tools, binary):
    # Independent smoke checks outside the six tasks, with a cold process per repo.
    probes = {
        "django": ("django/utils/encoding.py:107:5", "django/http/response.py:632:"),
        "cpython": ("Lib/functools.py:35:5", "Lib/functools.py:513:"),
        "go": ("src/go/parser/interface.go:84:6", "src/go/parser/interface.go:162:"),
    }
    for repo, (target, hit) in probes.items():
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "calls.jsonl"
            cmd = (f"st refs {target} >/tmp/out && "
                   f"grep -F '{hit}' /tmp/out && wc -l /tmp/out")
            session(tools, repo, [cmd], "--optional", binary, "--log", log)
            calls = [json.loads(line)["argv"] for line in log.read_text().splitlines()]
            check(calls == [["refs", target]], "real call was not logged")
    print("All three cold reference checks passed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tools", type=Path)
    parser.add_argument("--binary", type=Path, help="check the actual optional executable")
    args = parser.parse_args()
    if args.binary:
        live_check(args.tools.resolve(), args.binary.resolve())
    else:
        verify(args.tools.resolve())
