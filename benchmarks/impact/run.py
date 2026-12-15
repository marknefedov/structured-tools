"""Replay a signature impact audit or grade a participant's saved JSON."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

VSCODE = "03c265b1adee71ac88f833e065f7bb956b60550a"
KUBERNETES = "f28b4c9efbca5c5c0af716d9f2d5702667ee8a45"
TS = "extensions/typescript-language-features/src"
CASES = {
    "resource-map": (VSCODE, TS, "utils/resourceMap.ts", "get"),
    "text-span": (VSCODE, TS, "typeConverters.ts", "/Range/fromTextSpan"),
    "cached-response": (VSCODE, TS, "tsServer/cachedResponse.ts", "execute"),
    "scheduler-heap": (KUBERNETES, "pkg/scheduler", "backend/heap/heap.go", "Delete"),
}


ANSWERS = ("vscode-cancellation", "kubernetes-state", "apd-set", "apd-cmp")


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def parse(text, calls_key):
    data = json.loads(text, object_pairs_hook=unique_object)
    if calls_key in ("vscode-cancellation", "kubernetes-state"):
        if not isinstance(data, list):
            raise ValueError("expected an array")
        return data
    keys = {calls_key, "other"}
    if calls_key in ("apd-set", "apd-cmp"):
        method = calls_key.removeprefix("apd-").capitalize()
        keys = {f"BigInt.{method}", f"Decimal.{method}"}
    if not isinstance(data, dict) or data.keys() != keys:
        raise ValueError(f"expected exactly {sorted(keys)}")
    for group in data.values():
        if not isinstance(group, dict):
            raise TypeError("expected a map of paths to line numbers")
        for path, lines in group.items():
            if not isinstance(lines, list) or not all(
                type(line) is int and line > 0 for line in lines
            ):
                raise ValueError(f"expected positive integer lines for {path!r}")
    return data


def replay(args):
    pin, scope, file, name = CASES[args.case]
    root = args.checkout
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True)
    if head.strip() != pin or subprocess.check_output(
        ["git", "status", "--porcelain"], cwd=root
    ):
        raise ValueError(f"expected a clean checkout at {pin}")
    binary = shutil.which(args.binary)
    if not binary:
        raise ValueError(f"cannot find executable {args.binary!r}")
    env = dict(
        os.environ, GOPROXY="off", GOTOOLCHAIN="local", NPM_CONFIG_OFFLINE="true"
    )
    env.setdefault("STRUCTURED_TOOLS_KEEP_WARM_SECS", "0")
    env.setdefault("STRUCTURED_TOOLS_TIMEOUT_SECS", "90")
    cmd = [os.path.abspath(binary), "refs", f"{scope}/{file}", name]
    raw = subprocess.check_output(
        cmd + ["--within", scope, "--usage"], cwd=root, env=env, timeout=180
    )
    result = parse(raw, "call_like")
    if args.case == "scheduler-heap":
        # The original Go prompt calls the direct-call category "calls".
        result["calls"] = result.pop("call_like")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=(*CASES, *ANSWERS))
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--checkout", type=Path, help="replay in a pinned checkout")
    mode.add_argument("--answer", type=Path, help="grade a saved answer offline")
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    args = parser.parse_args()
    key = "calls" if args.case == "scheduler-heap" else "call_like"
    if args.case in ANSWERS:
        if not args.answer:
            parser.error("this case needs a saved JSON answer via --answer")
        key = args.case
    fixture = Path(__file__).parent / args.case / "expected.json"
    start = time.monotonic()
    try:
        expected = parse(fixture.read_bytes(), key)
        actual = parse(args.answer.read_bytes(), key) if args.answer else replay(args)
    except (
        OSError,
        TypeError,
        ValueError,
        RecursionError,
        subprocess.SubprocessError,
    ) as error:
        print(
            f"{args.case} FAIL {time.monotonic() - start:.3f}s {error}", file=sys.stderr
        )
        return 1
    elapsed = time.monotonic() - start
    counts = []
    if isinstance(expected, list):
        # JSON true and 1 compare equal in Python. Require exact scalar types.
        matched = sum(type(a) is type(b) and a == b for a, b in zip(actual, expected))
        passed = len(actual) == matched == len(expected)
        counts.append(f"answers={matched}/{len(expected)}")
    else:
        for group in expected:
            got = sum(map(len, actual[group].values()))
            want = sum(map(len, expected[group].values()))
            counts.append(f"{group}={got}/{want}")
        passed = actual == expected
    print(args.case, "PASS" if passed else "FAIL", f"{elapsed:.3f}s", *counts)
    if not passed:
        print("received", json.dumps(actual, sort_keys=True), file=sys.stderr)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
