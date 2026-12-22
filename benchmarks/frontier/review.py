"""Non-model regression probes for the frozen and later builds, outside the six tasks."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile

from plan import DATA, HERE
from session import Channel, digest

PROFILE = """./python -B - <<'PYTHON'
import functools
from pathlib import Path
import sys
import unittest
from test.test_functools import TestUpdateWrapper
calls = set()
code = functools.update_wrapper.__code__
assert Path(code.co_filename).resolve() == Path("Lib/functools.py").resolve()
def observe(frame, event, arg):
    if event == "call" and frame.f_code is code:
        caller = frame.f_back
        if caller.f_code.co_filename.endswith("/test/test_functools.py"):
            calls.add(caller.f_lineno)
sys.setprofile(observe)
result = unittest.TextTestRunner().run(unittest.defaultTestLoader.loadTestsFromTestCase(TestUpdateWrapper))
sys.setprofile(None)
assert result.wasSuccessful() and calls
print("Direct runtime callers", sorted(calls))
for filename in ("cold", "warm"):
    lines = Path("/tmp", filename).read_text().splitlines()
    hits = {int(row.split(":")[1]) for row in lines if row.startswith("Lib/test/test_functools.py:")}
    print(filename, "runtime callers missing from refs", sorted(calls - hits))
PYTHON"""
CHECK = "python3 tests/runtests.py --parallel 1 -v 0 requests_tests.test_accept_header"
PROBES = {
    "cpython": [
        "st refs Lib/functools.py:35:5 >/tmp/cold && cat /tmp/cold",
        "st refs Lib/functools.py:35:5 >/tmp/warm && cmp /tmp/cold /tmp/warm",
        PROFILE,
    ],
    "django": [
        CHECK,
        "st refs django/http/request.py:736:9",
        "st rename django/http/request.py:736:9=match_specificity --write && git diff --stat",
        CHECK,
        """python3 - <<'PYTHON'
from pathlib import Path
path = Path('django/http/request.py')
content = path.read_text()
old = 'operator.attrgetter("quality", "specificity")'
assert content.count(old) == 1
path.write_text(content.replace(old, 'operator.attrgetter("quality", "match_specificity")'))
PYTHON""",
        CHECK,
    ],
}


def probe(fixtures, name, stock=None):
    binary = stock.resolve() if stock else fixtures / "build/release/st"
    if not stock:
        assert digest(binary) == (fixtures / "binary.sha256").read_text().strip()
    print("Binary SHA-256", digest(binary), "stock" if stock else "adapted", flush=True)
    assert sp.check_output(["git", "rev-parse", "HEAD"], cwd=fixtures / name,
                           text=True).strip() == DATA["repositories"][name]["sha"]
    with tempfile.TemporaryDirectory(dir=fixtures) as tmp:
        tmp = Path(tmp)
        copy = tmp / name
        sp.run(["cp", "-a", "--reflink=auto", fixtures / name, copy], check=True)
        worker = Channel([sys.executable, "-B", HERE / "runner/shell.py", copy, fixtures,
                          "--optional", binary, "--log", tmp / "calls.jsonl"], tmp, sys.stderr)
        try:
            worker.call("initialize", protocolVersion="2025-06-18")
            if stock:
                # Direct calls bypass runner/st and its Pyright PATH change.
                setup = ('test "$(command -v pyright-langserver)" = /node_modules/.bin/pyright-langserver'
                         ' && /libexec/st status')
                env = worker.call("tools/call", name="bash", arguments={"command": setup})
                print(env["content"][0]["text"], flush=True)
                if env["isError"]:
                    raise RuntimeError("stock environment check failed")
            for number, command in enumerate(PROBES[name], 1):
                if stock and command.startswith("st "):
                    command = "/libexec/" + command.replace(" --write", "")
                output = worker.call("tools/call", name="bash", arguments={"command": command})
                print(name, number, output["content"][0]["text"], flush=True)
        finally:
            worker.close()
        lines = (tmp / "calls.jsonl").read_text().splitlines()
        if stock and lines:
            raise RuntimeError("wrapper unexpectedly invoked")
        for line in lines:
            print(json.loads(line)["argv"])


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("fixtures", type=Path)
    p.add_argument("repo", choices=PROBES)
    p.add_argument("--stock", type=Path, help="stock file-IPC executable with write-by-default rename")
    args = p.parse_args()
    probe(args.fixtures.resolve(), args.repo, args.stock)
