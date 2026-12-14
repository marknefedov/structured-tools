"""Time offline checks across manual edits on a warm language server."""

import argparse
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from statistics import median

from feedback import CASES
from ide import client

# Only the return type changes at the call site. The edited function itself
# stays valid, so an error in the wrong file cannot satisfy the benchmark.
# Untouched caller, changed definition, expected one-based error position.
CALLERS = {
    "go": (
        "package feedback\n\nfunc use() int { return total(1) }\n",
        'func total(x int) string { return "bad" }',
        "3:25",
    ),
    "python": (
        "from app import total\n\n\ndef use() -> int:\n    return total(1)\n",
        'def total(x: int) -> str:\n    return "bad"',
        "5:12",
    ),
    "typescript": (
        'import {total} from "./app";\nexport function use(): number {\n  return total(1);\n}\n',
        'function total(x: number): string { return "bad"; }',
        "3:3",
    ),
}


def run(binary, lang, root, passes, uses=False):
    server, path, marker, config, header, good = CASES[lang]
    caller, bad, pos = CALLERS[lang]
    other = "use" + Path(path).suffix
    prefix = header + ("export " if lang == "typescript" else "")
    (root / ".git").mkdir()
    (root / marker).write_text(config)
    (root / other).write_text(caller)
    (root / path).write_text(prefix + good + "\n")
    env = dict(
        os.environ,
        GOPROXY="off",
        GOTOOLCHAIN="local",
        npm_config_offline="true",
        STRUCTURED_TOOLS_KEEP_WARM_SECS="0",
    )

    def check(args, count, errors, label):
        start = time.monotonic()
        result = subprocess.run(
            [binary, "check", *args],
            check=False,
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        elapsed = 1000 * (time.monotonic() - start)
        details = result.stdout + result.stderr
        found = [
            line.split(" error ", 1)[0]
            for line in result.stdout.splitlines()
            if " error " in line
        ]
        if (
            result.returncode != int(bool(errors))
            or f"checked {count}/{count}, errors {len(errors)}," not in details
            or found != errors
        ):
            raise RuntimeError(
                f"{label}, expected errors {errors}, exit {result.returncode} after {elapsed:.1f} ms\n{details}"
            )
        return elapsed

    # Keep one connection across CLI processes. Let the CLI select the server
    # and verify that the same server handles all measured invocations.
    with subprocess.Popen(
        [binary], cwd=root, env=env, stdin=-1, stdout=-1, text=True, encoding="utf-8"
    ) as proc:
        call = client(proc, root, server, path)

        def server_pid():
            running = call("status", include_available=False)["servers"]
            if server not in running:
                raise RuntimeError(f"Expected {server}, running servers {running}")
            return running[server]

        # Run separate edit cycles so no earlier check can notify the server
        # of a change on behalf of --uses. Never name the caller in this mode.
        if uses:
            modes = [
                ("edited only", [path], 1),
                ("--uses total", [path, "--uses", "total"], 2),
            ]
        else:
            modes = [
                ("caller first", [other, path], 2),
                ("caller last", [path, other], 2),
            ]
        call("status", include_available=False)
        _, args, count = modes[0]
        check(args, count, [], "warmup")
        pid = server_pid()
        for mode, args, count in modes:
            times = {"good": [], "broken": [], "fixed": []}
            for i in range(passes):
                for step, body in [("good", good), ("broken", bad), ("fixed", good)]:
                    source = prefix + body + "\n"
                    (root / path).write_text(source)
                    label = f"{mode}, pass {i + 1}, {step}"
                    errors = (
                        [f"{other}:{pos}"] if step == "broken" and count == 2 else []
                    )
                    times[step].append(check(args, count, errors, label))
                    if (root / other).read_text() != caller or (
                        root / path
                    ).read_text() != source:
                        raise RuntimeError(f"{label}, check modified source")
                    if server_pid() != pid:
                        raise RuntimeError(f"{label}, server restarted")
            metrics = ", ".join(f"{k} {median(v):.1f}" for k, v in times.items())
            result = f"{other}:{pos}" if count == 2 else "no errors"
            print(f"PASS {server} {mode} {result}, median ms {metrics}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("language", choices=[*CALLERS, "all"])
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    parser.add_argument("--passes", type=int, default=1)
    parser.add_argument(
        "--uses",
        action="store_true",
        help="Compare checking only the edited file with automatic caller discovery",
    )
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary or args.passes < 1:
        parser.error("Provide a binary and a positive pass count")
    failed = False
    for language in CALLERS if args.language == "all" else [args.language]:
        try:
            with tempfile.TemporaryDirectory() as tmp:
                run(
                    os.path.abspath(binary),
                    language,
                    Path(tmp).resolve(),
                    args.passes,
                    args.uses,
                )
        except (RuntimeError, ValueError, OSError, subprocess.TimeoutExpired) as exc:
            print(f"FAIL {language} {exc}", flush=True)
            failed = True
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
