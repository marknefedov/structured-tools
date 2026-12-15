"""Prepare and score one disposable checkout. Grading executes the submitted code."""

import argparse
import json
import os
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args])


def prepare(case, info, sources, target):
    project = info["project"]
    pin = json.loads((HERE / "revisions.json").read_text())[project]["commit"]
    src = sources / project
    if git(src, "rev-parse", "HEAD").decode().strip() != pin or git(src, "status", "--porcelain"):
        raise SystemExit(f"Expected clean {project} at {pin}")
    # Load the exact index, including original line endings, into a new repo.
    # Commit the seeded snapshot without linking its history to the clean pin.
    target.mkdir()
    git(target, "init", "-q")
    git(target, "fetch", "-q", "--no-tags", "--no-write-fetch-head", "--depth=1", src.resolve(), pin)
    git(target, "read-tree", "--reset", "-u", pin)
    if project == "reselect":
        shim = HERE.parent / "reviews" / "reselect" / "offline.sh"
        subprocess.run(["bash", shim, target], check=True)
    if (case / "setup.sh").exists():
        subprocess.run(["bash", case / "setup.sh", target], check=True)
        git(target, "add", "-u")
    git(target, "-c", "user.name=Tester", "-c", "user.email=test@example.org",
        "commit", "-qm", "Initial snapshot")


def check_tree(info, target):
    if git(target, "rev-parse", "HEAD^{tree}").decode().strip() != info["start_tree"]:
        raise SystemExit("Incorrect starting snapshot")


def grade(case, info, target):
    changed = git(target, "diff", "--name-only", "--no-renames", "HEAD", "-z")
    changed += git(target, "ls-files", "--others", "--exclude-standard", "-z")
    extra = {os.fsdecode(p) for p in changed.split(b"\0") if p} - set(info["files"])
    if extra:
        raise SystemExit(f"Out of scope: {sorted(extra)}")
    env = dict(os.environ, GOWORK="off", GOPROXY="off", GOMAXPROCS="2", PYTHONDONTWRITEBYTECODE="1")
    env.pop("PYTHONOPTIMIZE", None)
    result = subprocess.run(["bash", case / "grade.sh", target], env=env, timeout=140)
    raise SystemExit(result.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "grade"])
    parser.add_argument("case", choices=sorted(p.name for p in (HERE / "cases").iterdir() if p.is_dir()))
    parser.add_argument("target", type=Path)
    parser.add_argument("--sources", type=Path, help="directory of clean pinned checkouts")
    args = parser.parse_args()
    target = args.target.resolve()
    case = HERE / "cases" / args.case
    info = json.loads((case / "case.json").read_text())
    if args.action == "prepare":
        if not args.sources:
            parser.error("prepare needs --sources")
        prepare(case, info, args.sources.resolve(), target)
        check_tree(info, target)
        print(info["prompt"])
    else:
        check_tree(info, target)
        grade(case, info, target)


if __name__ == "__main__":
    main()
