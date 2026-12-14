"""Check the exact diagnostics in fresh copies of the two proposed refactors."""

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

CASES = {
    "mux": ("mux.go", "mapFromPairsToString", ["route.go:816:12"]),
    "reselect": (
        "src/utils.ts",
        "collectInputSelectorResults",
        ["src/createSelectorCreator.ts:477:15", "src/createSelectorCreator.ts:483:15"],
    ),
}


def run(binary, project, checkout, passes):
    path, name, locations = CASES[project]
    env = dict(os.environ, STRUCTURED_TOOLS_KEEP_WARM_SECS="0", GOPROXY="off")
    for i in range(1, passes + 1):
        with tempfile.TemporaryDirectory() as tmp:
            root = shutil.copytree(checkout, Path(tmp) / project, symlinks=True)
            result = subprocess.run(
                [binary, "check", path, "--uses", name],
                check=False,
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
        found = [
            line.split(" error ", 1)[0]
            for line in result.stdout.splitlines()
            if " error " in line
        ]
        expected = f"checked 2/2, errors {len(locations)}, warnings 0"
        if (
            result.returncode != 1
            or found != locations
            or result.stderr.strip() != f"error: {expected}"
        ):
            raise SystemExit(
                f"FAIL {project} {i}, exit {result.returncode}\n"
                f"{result.stdout}{result.stderr}"
            )
        print(f"PASS {project} {i} {', '.join(found)}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", choices=CASES)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("--passes", type=int, default=5)
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary or args.passes < 1:
        parser.error("Provide a binary and a positive pass count")
    run(os.path.abspath(binary), args.project, args.checkout, args.passes)
