"""Prepare blind review checkouts or verify the hidden tests on both revisions.

Use a fresh standalone clone. Preparation copies the working tree and .git,
so never use a checkout with private configuration or credentials. Verification
executes trusted local scripts and project code. Neither command fetches data.
"""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROJECTS = ("apd", "chi", "click", "httpx", "reselect")


def selection(value):
    first, _, last = value.partition(":")
    if (
        not first.isdecimal()
        or not last.isdecimal()
        or not 1 <= int(first) <= int(last) <= 10
    ):
        raise argparse.ArgumentTypeError("expected an inclusive range such as 1:5")
    return range(int(first), int(last) + 1)


def git(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo, timeout=30)


def load(project, repo):
    data = json.loads((HERE / project / "cases.json").read_text(encoding="utf-8"))
    pin = data["commit"]
    cases = data["cases"]
    if len(cases) != 10 or any(type(c["bug"]) is not bool for c in cases):
        raise ValueError("expected ten cases with boolean verdicts")
    if (
        not (repo / ".git").is_dir()
        or (repo / ".git").is_symlink()
        or git(repo, "rev-parse", "HEAD").decode().strip() != pin
        or git(repo, "status", "--porcelain", "--untracked-files=all")
    ):
        raise ValueError(f"expected a clean standalone clone at {pin}")
    return cases


def checkout(project, repo, target, change):
    # Copy without hard links. Keep only tracked files and Git metadata.
    others = {
        repo / os.fsdecode(name)
        for name in git(repo, "ls-files", "--others", "-z", "--directory").split(b"\0")
        if name
    }

    def ignore(path, names):
        return [name for name in names if Path(path, name) in others]

    shutil.copytree(repo, target, symlinks=True, ignore=ignore)
    if project == "reselect":
        shim = HERE.parent / "reviews" / "reselect" / "offline.sh"
        subprocess.run(["bash", shim, target], check=True, timeout=30)
    if change is None:
        return
    path = target / change["file"]
    if (
        not path.resolve().is_relative_to(target)
        or path.resolve() != path
        or ".git" in path.relative_to(target).parts
    ):
        raise ValueError("expected a regular source path inside the checkout")
    before, after = change["before"].encode(), change["after"].encode()
    original = path.read_bytes()
    if not before or before == after or original.count(before) != 1:
        raise ValueError(f"expected exactly one substitution in {path}")
    path.write_bytes(original.replace(before, after))
    if git(target, "diff", "--name-only", "-z") != os.fsencode(change["file"]) + b"\0":
        raise ValueError("expected a single unstaged source change")


def prepare(project, repo, output, cases, numbers):
    if output.is_relative_to(repo):
        raise ValueError("output must be outside the source checkout")
    output.mkdir()
    for number in numbers:
        checkout(project, repo, output / str(number), cases[number - 1])


def verify(project, repo, cases, numbers):
    env = dict(
        os.environ,
        GOPROXY="off",
        GOWORK="off",
        GOTOOLCHAIN="local",
        NPM_CONFIG_OFFLINE="true",
        PYTHONDONTWRITEBYTECODE="1",
    )
    for number in numbers:
        case = cases[number - 1]
        for label, change, expected in [
            ("original", None, 0),
            ("proposed", case, int(case["bug"])),
        ]:
            with tempfile.TemporaryDirectory() as tmp:
                target = Path(tmp).resolve() / "source"
                checkout(project, repo, target, change)
                probe = HERE / project / "verify.sh"
                result = subprocess.run(
                    ["bash", probe, target, str(number)],
                    env=env,
                    timeout=120,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if result.returncode != expected:
                    raise ValueError(
                        f"{project}/{number} {label}: expected {expected}, got {result.returncode}\n"
                        f"{result.stdout}{result.stderr}"
                    )
        print(f"PASS {project}/{number} original and proposed", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    for name in ["prepare", "verify"]:
        mode = modes.add_parser(name)
        mode.add_argument("project", choices=PROJECTS)
        mode.add_argument("checkout", type=Path)
        if name == "prepare":
            mode.add_argument("output", type=Path)
        mode.add_argument(
            "--cases", type=selection, default="1:10", metavar="FIRST:LAST"
        )
    args = parser.parse_args()
    try:
        repo = args.checkout.resolve()
        cases = load(args.project, repo)
        if args.action == "prepare":
            prepare(args.project, repo, args.output.resolve(), cases, args.cases)
        else:
            verify(args.project, repo, cases, args.cases)
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
