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
            opts = {} if enabled else {"feedback": False}
            # Change whitespace while preserving the original error, then repair it.
            for step, expr in enumerate(['"bad"', ' "bad"', "x + 1"]):
                content = body.replace("x + 1", expr)
                start = time.monotonic()
                reply = call(
                    "replace_symbol_body", name="total", content=content, **opts
                )
                times[enabled].append((time.monotonic() - start) * 1000)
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
        "mod usecase;\n",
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
    "cpp": (
        "inline ",
        "use.cpp",
        '#include "app.h"\nint x=total(1);',
        "int x",
        "int x, int y",
    ),
}


def exercise_caller(call, lang, root, file, passes):
    _, path, source, old, new = CALLERS[lang]
    deadline = time.monotonic() + 60
    while True:
        try:
            call("diagnostics", path=path)
            refs = call("references", name="total", format="usage")
            if path in refs["call_like"]:
                break
        except (ValueError, TypeError):
            pass
        if time.monotonic() >= deadline:
            raise RuntimeError(f"No indexed reference in {path}")
        time.sleep(0.5)
    before = file.read_bytes()
    body = call("read_symbol", name="total")["source"]
    values = []
    for _ in range(passes):
        for changed, content in [(True, body.replace(old, new)), (False, body)]:
            start = time.monotonic()
            reply = call("replace_symbol_body", name="total", content=content)
            values.append(1000 * (time.monotonic() - start))
            feedback = reply.get("feedback", {})
            callers = feedback.get("callers", {})
            errors = callers.get("new", [])
            ok = any(e.startswith(path + ":") and " error " in e for e in errors)
            if (
                not reply.get("applied")
                or feedback.get("check_callers") is not True
                or callers.get("checked") != 1
                or ok != changed
                or (root / path).read_text() != source + "\n"
            ):
                raise RuntimeError(f"Incorrect caller feedback for {path}: {reply}")
        if file.read_bytes() != before:
            raise RuntimeError("Repair failed")
    return median(values)


def run(binary, lang, passes, callers=False):
    server, path, marker, config, header, body = CASES[lang]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        if callers and lang == "cpp":
            path = "app.h"
        file = root / path
        file.parent.mkdir(exist_ok=True)
        if callers:
            prefix, other, source, _, _ = CALLERS[lang]
            header = prefix + header
            (root / other).write_text(source + "\n")
        (root / marker).write_text(config)
        file.write_text(header + body + "\n")
        with subprocess.Popen(
            [binary], cwd=root, text=True, encoding="utf-8", stdin=-1, stdout=-1
        ) as proc:
            call = client(proc, root, server, path)
            if callers:
                ms = exercise_caller(call, lang, root, file, passes)
                print(
                    f"{server} passed {passes} caller break/repair cycles, median {ms:.1f} ms/edit"
                )
                return
            times = exercise(call, file, path, header, body, passes)
    print(
        f"{server} passed {passes} cycles per mode, median ms/edit "
        f"off {median(times[False]):.1f}, on {median(times[True]):.1f}"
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
        help="Break and repair a signature used by an untouched file",
    )
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary or args.passes < 1:
        parser.error("Provide a binary and a positive pass count")
    for lang in CASES if args.language == "all" else [args.language]:
        run(os.path.abspath(binary), lang, args.passes, args.callers)


if __name__ == "__main__":
    main()
