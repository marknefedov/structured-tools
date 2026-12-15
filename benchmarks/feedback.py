"""Measure automatic edit feedback in disposable projects with real servers."""

import argparse
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from statistics import median

from ide import client

# Server, path, project marker, configuration, file header, valid definition.
CASES = {
    "go": (
        "gopls",
        "app.go",
        "go.mod",
        "module example.org/feedback\n\ngo 1.24\n",
        "package feedback\n\n",
        "func total(x int) int { return x + 1 }",
    ),
    "rust": (
        "rust-analyzer",
        "src/lib.rs",
        "Cargo.toml",
        '[package]\nname="feedback"\nversion="0.1.0"\nedition="2024"\n',
        "",
        "pub fn total(x: i32) -> i32 { x + 1 }",
    ),
    "python": (
        "pyright-langserver",
        "app.py",
        "pyrightconfig.json",
        '{"typeCheckingMode":"basic"}',
        "",
        "def total(x: int) -> int:\n    return x + 1",
    ),
    "typescript": (
        "typescript-language-server",
        "app.ts",
        "tsconfig.json",
        '{"compilerOptions":{"strict":true,"target":"es2020"}}',
        "",
        "function total(x: number): number { return x + 1; }",
    ),
    "cpp": (
        "clangd",
        "app.cpp",
        "compile_flags.txt",
        "-std=c++17\n",
        "",
        "int total(int x) { return x + 1; }",
    ),
}


def timed_edit(call, content, enabled, times):
    opts = {} if enabled else {"feedback": False}
    start = time.monotonic()
    reply = call("replace_symbol_body", name="total", content=content, **opts)
    times[enabled].append((time.monotonic() - start) * 1000)
    return reply


def exercise(call, file, path, header, body, passes):
    # Warm the project before timing edits.
    deadline = time.monotonic() + 60
    while True:
        try:
            call("read_symbol", name="total")
            call("diagnostics")
            break
        except ValueError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.5)

    times = {True: [], False: []}
    for i in range(passes):
        for enabled in [True, False] if i % 2 == 0 else [False, True]:
            # Change whitespace while preserving the original error, then repair it.
            for step, expr in enumerate(['"bad"', ' "bad"', "x + 1"]):
                content = body.replace("x + 1", expr)
                reply = timed_edit(call, content, enabled, times)
                if (
                    not reply.get("applied")
                    or file.read_text() != header + content + "\n"
                ):
                    raise RuntimeError(f"Incorrect edit on {path}: {reply}")
                if not enabled:
                    ok = "feedback" not in reply
                elif step == 0:
                    info = reply.get("feedback", {})
                    ok = info.get("checked") == 1 and any(
                        d.startswith(path + ":") and " error " in d
                        for d in info.get("new", [])
                    )
                else:
                    ok = reply.get("feedback") == {"checked": 1}
                if not ok:
                    raise RuntimeError(
                        f"{path} pass {i + 1}, step {step + 1}, feedback={enabled}: {reply}"
                    )
    return times


# Header, untouched file, source, argument to replace, new arguments.
CALLERS = {
    "go": ("", "use.go", "package feedback\nvar _ = total(1)", "x int", "x, y int"),
    "rust": (
        "",
        "src/usecase.rs",
        "pub fn get() -> i32 { super::total(1) }",
        "x: i32",
        "x: i32, y: i32",
    ),
    "typescript": (
        "export ",
        "use.ts",
        'import {total} from "./app";\nconst result = total(1);',
        "x: number",
        "x: number, y: number",
    ),
    "python": (
        "",
        "usecase.py",
        "from app import total\nresult = total(1)",
        "x: int",
        "x: int, y: int",
    ),
    # C linkage keeps the symbol ID stable in clangd's index when a parameter
    # changes. The third caller is not reopened between the break and repair.
    "cpp": (
        'extern "C" inline ',
        "use.cpp",
        '#include "app.h"\ninline int x=total(1);',
        "int x",
        "int x, int y",
    ),
}


def caller_fixture(root, lang, count):
    prefix, path, source, _, _ = CALLERS[lang]
    base = Path(path)
    paths = [base] + [base.with_stem(f"{base.stem}{i}") for i in range(2, count + 1)]
    if lang == "rust":
        prefix = "".join(f"mod {p.stem};\n" for p in paths)
    for p in paths:
        (root / p).write_text(source + "\n")
    return prefix, [p.as_posix() for p in paths]


def caller_feedback_ok(feedback, paths, broken):
    if (
        feedback.get("checked") != 1
        or "unchecked" in feedback
        or feedback.get("check_callers") is not True
    ):
        return False

    # The server samples at most two files in URI order.
    sampled = sorted(paths)[:2]
    expected = {"checked": len(sampled)}
    if len(paths) > len(sampled):
        expected["unchecked"] = len(paths) - len(sampled)
    callers = feedback.get("callers", {})
    if broken:
        errors = callers.get("new", [])
        if {e.partition(":")[0] for e in errors if " error " in e} != set(sampled):
            return False
        expected["new"] = errors
    # In particular, repair must not leave new or current diagnostics.
    return callers == expected


def exercise_caller(call, lang, root, file, passes, paths):
    _, _, source, old, new = CALLERS[lang]
    deadline = time.monotonic() + 60
    while True:
        try:
            for path in paths:
                call("diagnostics", path=path)
            refs = call("references", name="total", format="usage")
            if all(path in refs["call_like"] for path in paths):
                break
        except (ValueError, TypeError):
            pass
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Missing indexed references for {paths}")
        time.sleep(0.5)

    before = file.read_bytes()
    after = before.replace(old.encode(), new.encode())
    body = call("read_symbol", name="total")["source"]
    times = {True: [], False: []}
    for i in range(passes):
        for enabled in [True, False] if i % 2 == 0 else [False, True]:
            for broken, content in [(True, body.replace(old, new)), (False, body)]:
                reply = timed_edit(call, content, enabled, times)
                ok = (
                    caller_feedback_ok(reply.get("feedback", {}), paths, broken)
                    if enabled
                    else "feedback" not in reply
                )
                if (
                    not reply.get("applied")
                    or not ok
                    or file.read_bytes() != (after if broken else before)
                    or any((root / p).read_text() != source + "\n" for p in paths)
                ):
                    raise RuntimeError(
                        f"{paths} pass {i + 1}, broken={broken}, feedback={enabled}: {reply}"
                    )
    return times


def run(binary, lang, passes, caller_count=0):
    server, path, marker, config, header, body = CASES[lang]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        if caller_count and lang == "cpp":
            path = "app.h"
        file = root / path
        file.parent.mkdir(exist_ok=True)
        if caller_count:
            prefix, paths = caller_fixture(root, lang, caller_count)
            header = prefix + header
        (root / marker).write_text(config)
        file.write_text(header + body + "\n")
        with subprocess.Popen(
            [binary], cwd=root, text=True, encoding="utf-8", stdin=-1, stdout=-1
        ) as proc:
            call = client(proc, root, server, path)
            if caller_count:
                times = exercise_caller(call, lang, root, file, passes, paths)
            else:
                times = exercise(call, file, path, header, body, passes)
    label = (
        f" ({caller_count} caller{'s' if caller_count > 1 else ''})"
        if caller_count
        else ""
    )
    print(
        f"{server}{label} passed {passes} cycles per mode, median ms/edit "
        f"off {median(times[False]):.1f}, on {median(times[True]):.1f}",
        flush=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("language", choices=[*CASES, "all"])
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    parser.add_argument("--passes", type=int, default=1)
    parser.add_argument(
        "--callers",
        action="store_true",
        help="Break and repair a signature used by one, two and three untouched files",
    )
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary or args.passes < 1:
        parser.error("Provide a binary and a positive pass count")
    for lang in CASES if args.language == "all" else [args.language]:
        for count in (1, 2, 3) if args.callers else (0,):
            run(os.path.abspath(binary), lang, args.passes, count)


if __name__ == "__main__":
    main()
