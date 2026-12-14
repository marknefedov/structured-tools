"""Measure one trusted Bash command per invocation on a local POSIX host.

Use one long-lived parent shell, a disposable checkout and a private log per
trial. Pipe the entire command, including newlines, into stdin. Shell state
resets each round, but files and detached brokers can persist. Use one writer
at a time. This adapter provides no sandbox. It inherits PATH and credentials.
For the shell arm, start with a PATH free of the tools being compared.

Logs contain full commands and displayed output, which may contain secrets.
Keep logs private and outside the checkout. Summary reads data only, never
replays commands, and requires tiktoken with o200k_base already cached. It
counts command and displayed output text separately, excluding prompts,
reasoning, tool definitions and final answers.
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

LIMIT = 18


def measure(repo, env, command, number):
    start = time.time()
    try:
        proc = subprocess.run(
            ["bash", "-c", command],
            cwd=repo,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=155,
            check=False,
        )
        output = proc.stdout.decode(errors="replace")
        status = proc.returncode
    except subprocess.TimeoutExpired as error:
        output = (error.stdout or b"").decode(errors="replace") + "\nShell timeout."
        status = 124
    seconds = time.time() - start
    if len(output) > 19000:
        output = output[:14000] + "\n...trimmed...\n" + output[-4800:]
    output = f"Round {number}/{LIMIT}. Exit {status}.\n{output.rstrip()}\n"
    return {"command": command, "output": output, "start": start, "seconds": seconds}


def record(repo, log, binary, command, default_lease=False):
    repo, log = repo.resolve(), log.resolve()
    if log.is_relative_to(repo):
        raise ValueError("keep the log outside the checkout")
    env = dict(
        os.environ,
        STRUCTURED_TOOLS_KEEP_WARM_SECS="240",
        STRUCTURED_TOOLS_TIMEOUT_SECS="65",
        GOPROXY="off",
        GOTOOLCHAIN="local",
        GOTELEMETRY="off",
        GOMAXPROCS="2",
        GOMEMLIMIT="2900MiB",
        CARGO_NET_OFFLINE="true",
        NPM_CONFIG_OFFLINE="true",
        PYTHONDONTWRITEBYTECODE="1",
    )
    if default_lease:
        env.pop("STRUCTURED_TOOLS_KEEP_WARM_SECS", None)
    with open(
        log,
        "a+",
        encoding="utf-8",
        opener=lambda path, flags: os.open(path, flags, 0o600),
    ) as stream:
        stream.seek(0)
        number = sum(1 for _ in stream) + 1
        if number > LIMIT:
            raise ValueError("Round limit reached")
        with tempfile.TemporaryDirectory(dir=log.parent) as tmp:
            if binary:
                target = binary.resolve(strict=True)
                if not target.is_file() or not os.access(target, os.X_OK):
                    raise ValueError(f"expected an executable file at {target}")
                (Path(tmp) / "st").symlink_to(target)
                env["PATH"] = tmp + os.pathsep + env.get("PATH", os.defpath)
            row = measure(repo, env, command, number)
        print(json.dumps(row), file=stream)
    return row["output"]


def summary(log):
    from unittest.mock import patch

    import tiktoken

    rows = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
    if not rows:
        raise ValueError("empty trial log")
    # Block the tokenizer's download fallback on a cache miss.
    missing = ValueError("cache tiktoken's o200k_base vocabulary before offline use")
    with patch("tiktoken.load.read_file", side_effect=missing):
        encoding = tiktoken.get_encoding("o200k_base")
    commands, output = (
        sum(len(encoding.encode_ordinary(row[key])) for row in rows)
        for key in ("command", "output")
    )
    return {
        "rounds": len(rows),
        "command_tokens": commands,
        "output_tokens": output,
        "total_tokens": commands + output,
        "shell_seconds": round(sum(row["seconds"] for row in rows), 2),
        "elapsed_seconds": round(
            rows[-1]["start"] + rows[-1]["seconds"] - rows[0]["start"], 2
        ),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--log", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--repo", type=Path, help="run one command from stdin here")
    mode.add_argument("--summary", action="store_true", help="count saved text offline")
    parser.add_argument("--binary", type=Path, help="expose this executable as st")
    parser.add_argument(
        "--default-lease",
        action="store_true",
        help="use the binary's default broker lifetime",
    )
    args = parser.parse_args()
    try:
        if args.summary:
            print(json.dumps(summary(args.log)))
        else:
            sys.stdout.write(
                record(
                    args.repo,
                    args.log,
                    args.binary,
                    sys.stdin.read(),
                    args.default_lease,
                )
            )
    except (OSError, ValueError, ImportError, KeyError, TypeError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
