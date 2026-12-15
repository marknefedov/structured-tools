"""Exercise a real language server and compiler on a disposable extraction."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from probe import rpc

GO = """package cart

func total(price int, qty int) int {
    amount := price * qty
    if amount > 100 {
        amount -= amount / 10
    }
    return amount + 5
}

func checkout(p, n int) int { return total(p, n) }

var ready bool
func init() { ready = true }
type Badge struct { N int }
func (b Badge) String() string { return "badge" }
func (b Badge) unused() {}
"""
RUST = """pub fn total(price: i32, qty: i32) -> i32 {
    let mut amount = price * qty;
    if amount > 100 {
        amount -= amount / 10;
    }
    amount + 5
}

pub fn checkout(p: i32, n: i32) -> i32 { total(p, n) }
"""
CASES = [(0, 0, 5), (11, 9, 104), (25, 4, 105), (101, 1, 96), (17, 7, 113)]


def fixture(root, lang):
    if lang == "go":
        (root / "go.mod").write_text("module example.org/cart\n\ngo 1.24\n")
        checks = "".join(
            f"if checkout({p}, {n}) != {want} {{ t.Fatal({p}, {n}) }}\n"
            for p, n, want in CASES
        )
        (root / "cart_test.go").write_text(
            'package cart\nimport ("testing";"fmt")\nfunc TestTotal(t *testing.T) {\n'
            'if !ready || fmt.Sprint(Badge{7}) != "badge" { t.Fatal("implicit use broken") }\n'
            + checks
            + "}\n"
        )
        return "gopls", "cart.go", GO, ["go", "test", "-count=1", "./..."]
    (root / "src").mkdir()
    (root / "tests").mkdir()
    (root / "Cargo.toml").write_text(
        '[package]\nname = "cart"\nversion = "0.1.0"\nedition = "2024"\n'
    )
    checks = "".join(
        f"assert_eq!(cart::checkout({p},{n}), {want});\n" for p, n, want in CASES
    )
    (root / "tests/cart.rs").write_text("#[test] fn check() {\n" + checks + "}\n")
    return (
        "rust-analyzer",
        "src/lib.rs",
        RUST,
        ["cargo", "test", "--offline", "--quiet"],
    )


def client(proc, root, server, path):
    rpc(
        proc,
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "ide-probe", "version": "1"},
        },
    )
    rpc(proc, "notifications/initialized", {})

    def call(tool, **kwargs):
        params = dict(
            path=kwargs.pop("path", path), root=str(root), server=server, **kwargs
        )
        reply = rpc(proc, "tools/call", {"name": tool, "arguments": params})
        text = reply["content"][0]["text"]
        if reply.get("isError"):
            raise ValueError(text)
        return json.loads(text)

    return call


def go_guards(call, root, command):
    for name, reason in [("init", "entry point"), ("(Badge).String", "interface")]:
        try:
            call("safe_delete_symbol", name=name, dry_run=True)
        except ValueError as exc:
            if reason not in str(exc):
                raise
        else:
            raise RuntimeError(f"Would delete implicit use of {name}")
    call("safe_delete_symbol", name="(Badge).unused", dry_run=True)
    # The body still compiles, but the test file now calls the wrong signature.
    original = call("read_symbol", name="checkout")["source"]
    changed = original.replace("n int", "n, extra int")
    result = call("replace_symbol_body", name="checkout", content=changed)
    if not result.get("feedback", {}).get("check_callers"):
        raise RuntimeError(f"No caller warning: {result}")
    errors = result["feedback"].get("callers", {}).get("new", [])
    if not any("cart_test.go:" in e and "not enough arguments" in e for e in errors):
        raise RuntimeError(f"No diagnostic for broken caller: {result}")
    run = subprocess.run(
        command, cwd=root, capture_output=True, text=True, timeout=120, check=False
    )
    if (
        not run.returncode
        or "not enough arguments in call to checkout" not in run.stderr
    ):
        raise RuntimeError(f"Missing compiler failure in caller: {run.stderr}")
    call("replace_symbol_body", name="checkout", content=original)
    subprocess.run(command, cwd=root, check=True, timeout=120)


def exercise(proc, root, lang, server, path, original, command):
    call = client(proc, root, server, path)

    def inspect():
        return call("read_symbol", name="total", context=True)["context"]

    file = root / path
    deadline = time.monotonic() + 60
    while True:
        try:
            context = inspect()
            callers = context.get("callers")
            if isinstance(callers, list) and any("checkout" in c for c in callers):
                break
        except ValueError:
            context = None
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Missing caller after indexing: {context}")
        time.sleep(0.5)

    if lang == "go":
        go_guards(call, root, command)
        file.write_text(original.replace("amount + 5", '"bad"'))
        errors = inspect()["diagnostics"]
        if not isinstance(errors, list) or not any(
            "error" in d and "bad" in d for d in errors
        ):
            raise RuntimeError(f"Missed seeded type mismatch: {errors}")
        file.write_text(original)
        if inspect()["diagnostics"] != []:
            raise RuntimeError("Stale diagnostic after repair")

    line = next(i for i, s in enumerate(original.splitlines()) if "price * qty" in s)
    args = {"line": line, "end_line": line + 3}
    preview = call("extract_function", **args)
    if file.read_text() != original or "feedback" in preview:
        raise RuntimeError("Preview changed the file or checked an unapplied edit")
    changed = original + "// concurrent edit\n"
    file.write_text(changed)
    try:
        call("extract_function", **args, preview_id=preview["preview_id"])
    except ValueError as exc:
        if "preview again" not in str(exc):
            raise
    else:
        raise RuntimeError("Stale preview accepted")
    if file.read_text() != changed:
        raise RuntimeError("Concurrent edit lost")
    file.write_text(original)
    preview = call("extract_function", **args)
    expected = original.splitlines(keepends=True)
    for hunk in reversed(preview["changes"]):
        i = hunk["line"] - 1
        before = hunk["before"].splitlines(keepends=True)
        if expected[i : i + len(before)] != before:
            raise RuntimeError("Incorrect preview context")
        expected[i : i + len(before)] = [hunk["after"]]
    applied = call("extract_function", **args, preview_id=preview["preview_id"])
    if applied.get("feedback") != {"checked": 1}:
        raise RuntimeError(f"Expected clean extraction feedback: {applied}")
    result = file.read_text()
    if result != "".join(expected) or result == original:
        raise RuntimeError("Applied edit differs from preview")
    if "price * qty" in call("read_symbol", name="total")["source"]:
        raise RuntimeError("Calculation still in original function")
    subprocess.run(command, cwd=root, check=True, timeout=120)
    print(
        f"{lang} passed caller, preview, stale edit, feedback and {len(CASES)} behavior checks"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("language", choices=["go", "rust"])
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary:
        parser.error("Provide --binary or set STRUCTURED_TOOLS")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        server, path, original, command = fixture(root, args.language)
        (root / path).write_text(original)
        subprocess.run(command, cwd=root, check=True, timeout=120)
        with subprocess.Popen(
            [os.path.abspath(binary)],
            cwd=root,
            text=True,
            encoding="utf-8",
            stdin=-1,
            stdout=-1,
        ) as proc:
            exercise(proc, root, args.language, server, path, original, command)


if __name__ == "__main__":
    main()
