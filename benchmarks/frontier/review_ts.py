"""Check an installed st against tsc on a fresh synthetic project. No model calls."""
import argparse
import os
from pathlib import Path
import re
import subprocess as sp


def probe(binary, target, previous):
    target.mkdir(mode=0o700)
    repo = target / "project"
    repo.mkdir()
    env = dict(os.environ, TMPDIR=str(target), HOME=str(target))

    def run(label, *args):
        p = sp.run(args, cwd=repo, env=env, text=True, capture_output=True, timeout=130)
        (target / f"{label}.out").write_text(p.stdout)
        (target / f"{label}.err").write_text(p.stderr)
        print(label, "exit", p.returncode, "rows", len(p.stdout.splitlines()),
              p.stderr.strip().splitlines()[:2], flush=True)
        return p

    def compiler(label):
        return run(label, "tsc", "--noEmit", "--pretty", "false")

    def snapshot():
        return {p.name: p.read_bytes() for p in repo.glob("*.ts")}

    (repo / "package.json").write_text('{"private":true}\n')
    (repo / "tsconfig.json").write_text(
        '{"compilerOptions":{"strict":true,"target":"ES2020","module":"commonjs"}}\n')
    api = repo / "api.ts"
    original = "export function greet(name: string) { return String(name) }\n"
    api.write_text(original)
    consumer = 'import { greet } from "./api"\ngreet("Ada")\n'
    for i in range(40):
        (repo / f"client{i:02}.ts").write_text(consumer)
    run("init", "git", "init", "-q").check_returncode()
    run("add", "git", "add", ".").check_returncode()
    run("commit", "git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
        "commit", "-qm", "Valid callers").check_returncode()
    compiler("clean").check_returncode()
    symbol = "api.ts:1:17"
    before = run("before", binary, "refs", symbol)
    client = repo / "client00.ts"
    client.write_text(consumer + 'greet("Lin")\n')
    after = run("after", binary, "refs", symbol)
    added = "client00.ts:3:1:"
    fresh = (before.returncode == after.returncode == 0 and added not in before.stdout
             and added in after.stdout)
    print("New call appears after external edit", fresh)
    client.write_text(consumer)
    api.write_text(original.replace(": string", ": number"))
    result = run("broken", binary, "check")
    expected = compiler("expected")
    locations = re.findall(r"^(.+\.ts)\((\d+),(\d+)\): error TS2345:", expected.stdout, re.M)
    reported = re.findall(r"^(.+\.ts):(\d+):(\d+): error:", result.stdout, re.M)
    exact = (result.returncode == 1 and expected.returncode != 0 and len(locations) == 40
             and sorted(locations) == sorted(reported))
    print("Compiler locations", len(locations), "reported", len(reported), "exact match", exact)
    api.write_text(original.replace(": string", ": string | number"))
    checked = run("repaired", binary, "check")
    clean = compiler("fixed")
    correct = fresh and exact and checked.returncode == clean.returncode == 0
    if not previous:
        short = run("short", binary, "refs", "-l", symbol)
        rows = {f"client{i:02}.ts:{line}" for i in range(40) for line in (1, 2)}
        matches = short.returncode == 0 and sorted(short.stdout.splitlines()) == sorted(rows)
        print("Short references match imports and calls", matches)
        initial = snapshot()
        preview = run("preview", binary, "rename", symbol + "=welcome", "--dry-run")
        unchanged = initial == snapshot() and preview.returncode == 0
        applied = run("rename", binary, "rename", symbol + "=welcome")
        renamed = snapshot() == {k: v.replace(b"greet", b"welcome") for k, v in initial.items()}
        final = compiler("renamed")
        print("Preview unchanged", unchanged, "rename matches expected files", renamed)
        correct &= matches and unchanged and renamed and applied.returncode == final.returncode == 0
    run("status", binary, "status")
    return correct


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("target", type=Path, help="new directory below TypeScript installation")
    parser.add_argument("--previous", action="store_true", help="skip commands added in 5b7ddd2")
    args = parser.parse_args()
    if not probe(args.binary.resolve(), args.target.resolve(), args.previous):
        raise SystemExit(1)
