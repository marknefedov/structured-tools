"""Summarize Xu's published Opus reference logs without running agent code.

Run with a checkout of agentconnect-md/lsp-vs-grep-token-study at
2da85f26f9fb6c8ea0eea99154d9194523413161. Validate the three input
files against the pinned revision, then compare the paired choice sets.
The forced-first condition is outside this comparison.
"""

import argparse
import hashlib
import json
from collections import Counter
from pathlib import Path
from statistics import mean

LOGS = {
    "Requests": (
        "ref_opus",
        "d4f2a2053ed60f30bc8fb1c3fad2abab617be6f25df7067594628bf2b9ea9bed",
    ),
    "Remeda": (
        "ref_ts_opus",
        "857a45fcb4642e5c3ca6ae9bce1d4d6f18a4b13ca45f1c251024c4bb54f52d8f",
    ),
    "Hono": (
        "ref_ts_hono_opus",
        "6dd603dd3c262dbc287c04f674f28599ac0388c0ce8cef2f5444cbe52273e7d3",
    ),
}


def summarize(raw):
    rows = [json.loads(line) for line in raw.splitlines()]
    targets = Counter(row["target"] for row in rows if row["arm"] == "A_grep")
    if set(targets.values()) != {3}:
        raise ValueError("expected three baseline episodes per target")
    results = {}
    for arm in ("A_grep", "B_lsp", "C_both"):
        runs = [r for r in rows if r["arm"] == arm]
        if Counter(r["target"] for r in runs) != targets:
            raise ValueError(f"{arm} targets differ from the baseline")
        if any(
            "error" in r or r["model"].replace(".", "-") != "claude-opus-4-8"
            for r in runs
        ):
            raise ValueError(f"unexpected model or failed run in {arm}")
        tokens = mean(r["tokens_total"] for r in runs)
        if arm == "A_grep":
            baseline = tokens
        results[arm] = {
            "runs": len(runs),
            "exact": sum(r["exact_match"] for r in runs),
            "mean_f1": round(mean(r["f1"] for r in runs), 3),
            "mean_tokens": round(tokens, 1),
            "delta_percent": round(100 * (tokens / baseline - 1), 1),
            "used_both": sum(
                {"find_references", "search_text"}.issubset(r["tool_calls"])
                for r in runs
            ),
        }
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    folder = parser.parse_args().checkout / "harness" / "runs"
    report = {}
    for repo, (stem, digest) in LOGS.items():
        path = folder / f"{stem}.jsonl"
        raw = path.read_bytes().replace(b"\r\n", b"\n")
        if hashlib.sha256(raw).hexdigest() != digest:
            parser.error(f"{path} differs from the published logs")
        report[repo] = summarize(raw)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
