"""Compare four apd reference queries over CLI and native --agent stdio.

Use the checkout and Go setup in impact/README.md, plus gopls and a cached
o200k_base vocabulary. Each cold query gets a new broker namespace. Go and
filesystem caches remain shared. Warm CLI and MCP each prime one checked
batch before timing subsequent batches. Quartiles use inclusive interpolation.

Token counts are local text estimates. CLI counts the st command and stdout
including final newlines. MCP counts compact tools/call params and
returned content text. The instructions, compact tools/list results and any
loader exchange are separate. Counts omit JSON-RPC framing and client UI.
"""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from statistics import median, quantiles
from unittest.mock import patch

from impact.run import parse
from probe import rpc

PIN = "e9c7a71a857984d501506a2ab1c5e6cc65be937d"


def compact(data):
    return json.dumps(data, separators=(",", ":"), ensure_ascii=False)


def targets():
    cases = {}
    for case in ("apd-set", "apd-cmp"):
        key = Path(__file__).parent / "impact" / case / "expected.json"
        for symbol, lines in parse(key.read_bytes(), case).items():
            file = symbol.split(".")[0].lower() + ".go"
            cases[file, symbol.replace(".", "/")] = lines
    return cases


def batch_series(call, cases, count, passes, prime):
    times = []
    sizes = set()
    for _ in range(passes + prime):
        start = time.perf_counter()
        replies = [call(file, name) for file, name in cases]
        times.append((time.perf_counter() - start) * 1000)
        for key, (_, text) in zip(cases, replies, strict=True):
            actual = parse(text, "call_like")["call_like"]
            if actual != cases[key]:
                raise ValueError(
                    f"{key[1]} call sites differ from the answer key: {actual}"
                )
        sizes.add(tuple(sum(map(count, part)) for part in zip(*replies, strict=True)))
    if len(sizes) != 1:
        raise ValueError("token counts changed between batches")
    queries, responses = sizes.pop()
    result = {"query_tokens": queries, "response_tokens": responses}
    if prime:
        result["prime_ms"] = round(times.pop(0), 2)
    q1, _, q3 = quantiles(times, n=4, method="inclusive")
    result.update(
        median_ms=round(median(times), 2),
        iqr_ms=round(q3 - q1, 2),
        batches_ms=[round(t, 2) for t in times],
    )
    return result


def tool(proc, tool_name, **arguments):
    params = {"name": tool_name, "arguments": arguments}
    reply = rpc(proc, "tools/call", params)
    if reply.get("isError"):
        raise ValueError(reply["content"])
    return compact(params), "".join(block["text"] for block in reply["content"])


def initialize(proc, count):
    info = rpc(
        proc,
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "surfaces", "version": "1"},
        },
    )
    rpc(proc, "notifications/initialized", {})
    catalog = rpc(proc, "tools/list", {})
    result = {
        "instructions_tokens": count(info.get("instructions", "")),
        "initial_catalog_tokens": count(compact(catalog)),
    }
    if not any(t["name"] == "references" for t in catalog["tools"]):
        query, reply = tool(proc, "load_tool", tool="references")
        catalog = rpc(proc, "tools/list", {})
        if not any(t["name"] == "references" for t in catalog["tools"]):
            raise ValueError("references absent after load_tool")
        result.update(
            load_query_tokens=count(query),
            load_response_tokens=count(reply),
            refreshed_catalog_tokens=count(compact(catalog)),
        )
    return result


def compare(binary, root, passes, tmp, count):
    cases = targets()
    (tmp / "st").symlink_to(binary)
    env = dict(
        os.environ,
        PATH=str(tmp) + os.pathsep + os.environ["PATH"],
        GOPROXY="off",
        GOTOOLCHAIN="local",
        GOTELEMETRY="off",
        GOMAXPROCS="2",
        STRUCTURED_TOOLS_TIMEOUT_SECS="65",
    )

    def isolated(lease):
        directory = tempfile.mkdtemp(dir=tmp)
        return dict(env, TMPDIR=directory, STRUCTURED_TOOLS_KEEP_WARM_SECS=str(lease))

    cold = iter([isolated(0) for _ in range(len(cases) * passes)])
    # Exercise the shipped CLI default. Do not mask a lost lease with
    # a benchmark-only override.
    warm = dict(env, TMPDIR=tempfile.mkdtemp(dir=tmp))
    warm.pop("STRUCTURED_TOOLS_KEEP_WARM_SECS", None)

    def cli(file, name, env):
        cmd = ["st", "refs", file, name, "--usage", "--within", "."]
        output = subprocess.check_output(cmd, cwd=root, env=env, timeout=155)
        return " ".join(cmd) + "\n", output.decode()

    result = {
        "passes": passes,
        "calls": {
            name: sum(map(len, lines.values())) for (_, name), lines in cases.items()
        },
    }
    result["cli_cold"] = batch_series(
        lambda f, n: cli(f, n, next(cold)), cases, count, passes, False
    )
    result["cli_warm"] = batch_series(
        lambda f, n: cli(f, n, warm), cases, count, passes, True
    )
    with subprocess.Popen(
        [binary, "--agent"],
        cwd=root,
        env=isolated(0),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    ) as proc:
        result["mcp_setup"] = initialize(proc, count)

        def mcp(file, name):
            return tool(
                proc, "references", path=file, name=name, format="usage", within="."
            )

        result["mcp_warm"] = batch_series(mcp, cases, count, passes, True)
    return result


def main():
    import tiktoken

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    parser.add_argument("--passes", type=int, default=5)
    args = parser.parse_args()
    root = args.checkout.resolve()
    binary = shutil.which(args.binary)
    if not binary or args.passes < 2:
        parser.error("provide a structured-tools binary and at least two passes")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True)
    if head.strip() != PIN or subprocess.check_output(
        ["git", "status", "--porcelain"], cwd=root
    ):
        parser.error(f"expected a clean apd checkout at {PIN}")
    with patch(
        "tiktoken.load.read_file", side_effect=ValueError("cache o200k_base first")
    ):
        enc = tiktoken.get_encoding("o200k_base")
    with tempfile.TemporaryDirectory() as tmp:
        result = compare(
            Path(binary).resolve(),
            root,
            args.passes,
            Path(tmp),
            lambda s: len(enc.encode_ordinary(s)),
        )
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
