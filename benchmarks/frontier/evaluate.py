"""Reapply one session's changes to pristine source and grade without a model."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile

from plan import HERE, TASKS
from session import write


def evaluate(fixtures, dest):
    row = json.loads((dest / "row.json").read_text())
    stats = json.loads((dest / "session.json").read_text())
    key = row["task"]
    base = fixtures / TASKS[key]["repository"]
    root = dest / "checkout"
    patch = sp.check_output(["git", "diff", "--binary", "--no-ext-diff", "HEAD"], cwd=root)
    extra = sp.check_output(["git", "ls-files", "-zo", "--exclude-standard"], cwd=root)
    (dest / "answer.patch").write_bytes(patch)
    with tempfile.TemporaryDirectory(dir=dest) as tmp:
        fresh = Path(tmp) / "graded"
        sp.run(["cp", "-a", "--reflink=auto", base, fresh], check=True)
        if patch:
            sp.run(["git", "apply", "--whitespace=nowarn", "-"], input=patch, cwd=fresh, check=True)
        proc = sp.run([sys.executable, "-B", HERE / "runner/shell.py",
                       fresh, fixtures, "--grade", key],
                      stdout=sp.PIPE, stderr=sp.STDOUT, timeout=450)
    (dest / "grade.log").write_bytes(proc.stdout)
    lines = proc.stdout.decode(errors="replace").splitlines()
    result = {"untracked": bool(extra), "has_patch": bool(patch)}
    for stage in ("scope", "key", "upstream"):
        records = [s for s in lines if s.startswith((stage + " FAIL", stage + " PASS"))]
        if len(records) != 1:
            raise RuntimeError(f"unresolved {stage} in {dest.name}, inspect grade.log")
        result[stage] = records[0] == stage + " PASS"
    result["pass"] = (proc.returncode == 0 and not extra and stats["status"] == "completed")
    write(dest / "grade.json", result)
    print(row["id"], result, flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("fixtures", type=Path)
    p.add_argument("dest", type=Path)
    args = p.parse_args()
    evaluate(args.fixtures.resolve(), args.dest.resolve())
