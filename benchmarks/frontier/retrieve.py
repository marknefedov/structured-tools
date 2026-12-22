"""Capture the frozen title queries with st find or st find -l. No inference."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess as sp
from time import monotonic

MANIFESTS = {
    "django": ("django.json", "a4bc35b8bc78c48601bbb5dd93393f0b249bd0e640a5e250802a7a3041446759"),
    "go": ("rc-go.json", "75a23fe34ec3b19080286c26c6f9922c09b1bfe3e9d5b557a286db330c8e7b70"),
}


def checked_inputs(keys, checkouts):
    data = {}
    for repo, (filename, digest) in MANIFESTS.items():
        raw = (keys / filename).read_bytes()
        if sha256(raw).hexdigest() != digest:
            raise ValueError(f"{repo}: manifest differs from the frozen plan")
        payload = json.loads(raw)
        root = checkouts / ("lookup-" + repo)
        rev = sp.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        if rev != payload["base"] or sp.check_output(["git", "status", "--porcelain"], cwd=root):
            raise ValueError(f"{repo}: wrong or dirty checkout")
        data[repo] = payload["rows"]
    return data


def capture(binary, keys, checkouts, out, lines=False):
    jobs = checked_inputs(keys, checkouts)
    command = [binary, "find"] + (["-l"] if lines else [])
    digest = sha256(binary.read_bytes()).hexdigest()
    out.mkdir(mode=0o700)
    print("Binary SHA-256", digest, flush=True)
    for split in ("dev", "held"):
        for repo, rows in jobs.items():
            root = checkouts / ("lookup-" + repo)
            seen = 0
            elapsed = 0
            for row in rows:
                if row["split"] != split:
                    continue
                start = monotonic()
                try:
                    p = sp.run([*command, row["query"]], cwd=root,
                               capture_output=True, timeout=60)
                    code, stdout, stderr = p.returncode, p.stdout, p.stderr
                except sp.TimeoutExpired as e:
                    code, stdout, stderr = 124, e.stdout or b"", e.stderr or b""
                seconds = monotonic() - start
                elapsed += seconds
                seen += 1
                result = dict(repo=repo, sha=row["sha"], binary=digest, split=split, lines=lines,
                              seconds=seconds, exit=code, stdout=stdout.decode(errors="replace"),
                              stderr=stderr.decode(errors="replace"))
                with (out / (row["sha"] + ".json")).open("x") as f:
                    json.dump(result, f)
                if seen % 10 == 0:
                    print(repo, split, seen, round(elapsed, 2), flush=True)
    if sha256(binary.read_bytes()).hexdigest() != digest:
        raise ValueError("binary changed during evaluation")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "keys", "checkouts", "out"):
        p.add_argument(name, type=Path)
    p.add_argument("--lines", action="store_true", help="use find -l (30 rows in 1d14d2f)")
    args = p.parse_args()
    capture(args.binary.resolve(), args.keys, args.checkouts, args.out, args.lines)
