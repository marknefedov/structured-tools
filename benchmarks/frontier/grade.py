"""Run outside the model session, on a fresh checkout plus the candidate patch."""

import argparse
import ast
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile

from plan import DATA, HERE, TASKS

KEYS = HERE / "keys"


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def paths(root, *args):
    return set(git(root, *args).decode().rstrip("\0").split("\0")) - {""}


def audit_migration(root, changed):
    """Compare compiler ASTs so that migrating callers cannot weaken tests."""
    from keys.compiler import migration
    touched = set()
    for name in paths(root, "grep", "-lz", "get_compiler", "HEAD", "--",
                      "django/*.py", "tests/*.py"):
        file = name.removeprefix("HEAD:")
        before = git(root, "show", name)
        expected = migration(ast.parse(before, file))
        actual = ast.parse((root / file).read_bytes(), file)
        require(ast.dump(actual) == ast.dump(expected), f"unexpected migration in {file}")
        touched.add(file)
    require(changed <= touched, f"out of scope: {changed - touched}")


def check_scope(root, key):
    changed = paths(root, "diff", "--name-only", "-z", "HEAD", "--")
    extra = paths(root, "ls-files", "-zo", "--exclude-standard")
    require(not extra, f"unexpected files: {extra}")
    for path in changed:
        require((root / path).is_file() and not (root / path).is_symlink(), path)
    if key == "B1":
        audit_migration(root, changed)
        return
    allowed = {
        "B2": "django/utils/dateparse.py",
        "B3": "Lib/unittest/*.py",
        "B4": "Lib/zipfile/**/*.py",
        "B5": "src/go/printer/*.go",
        "B6": "src/encoding/csv/*.go",
    }
    files = {str(p.relative_to(root)) for p in root.glob(allowed[key])
             if not p.name.endswith("_test.go")}
    require(changed <= files, f"out of scope: {changed - files}")


def grade(key, root, deps, upstream_only=False):
    task = TASKS[key]
    repo = task["repository"]
    pin = DATA["repositories"][repo]["sha"]
    require(git(root, "rev-parse", "HEAD").decode().strip() == pin, "wrong revision")
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    env.pop("PYTHONPATH", None)
    env.pop("PYTHONOPTIMIZE", None)
    if repo == "django":
        env["PYTHONPATH"] = str(root) + (os.pathsep + str(deps) if deps else "")
    if repo == "go":
        env.update(GOROOT=str(root), PATH=str(root / "bin") + os.pathsep + env["PATH"],
                   GOTOOLCHAIN="local", GOFLAGS="", GOPROXY="off", GOWORK="off")

    def run(*cmd):
        subprocess.run(cmd, check=True, cwd=root, env=env, timeout=180)

    # Record both the upstream suite and the independent checks, even on failure.
    failures = []
    def attempt(label, func):
        try:
            func()
            print(label, "PASS", flush=True)
        except (ValueError, SyntaxError, OSError, subprocess.SubprocessError) as exc:
            failures.append(label)
            print(label, "FAIL", exc, flush=True)

    def private_checks():
        if repo == "go":
            package = "go/printer" if key == "B5" else "encoding/csv"
            virtual = root / "src" / package / "frontier_oracle_test.go"
            with tempfile.TemporaryDirectory() as d:
                overlay = Path(d) / "overlay.json"
                overlay.write_text(json.dumps({"Replace": {
                    str(virtual): str(KEYS / (key + "_test.go"))
                }}))
                # Go 1.23 vet cannot open a virtual file. The ordinary suite runs vet.
                run("go", "test", "-count=1", "-vet=off", "-overlay", str(overlay),
                    "-run", "^TestFrontier", "-v", package)
        else:
            py = "./python" if repo == "cpython" else sys.executable
            run(py, "-B", str(KEYS / (key + ".py")), "-v")

    if not upstream_only:
        attempt("scope", lambda: check_scope(root, key))
        attempt("key", private_checks)
    attempt("upstream", lambda: run(*shlex.split(task["check"])))
    return not failures


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("key", choices=TASKS)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("--deps", type=Path, help="directory with Django dependencies")
    parser.add_argument("--upstream-only", action="store_true", help="preflight only")
    args = parser.parse_args()
    passed = grade(args.key, args.checkout.resolve(), args.deps.resolve() if args.deps else None,
                   args.upstream_only)
    sys.exit(0 if passed else 1)
