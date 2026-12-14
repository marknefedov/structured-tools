"""Probe a trusted, pinned checkout with read-only MCP calls and edit previews."""

import argparse
import json
import os
import subprocess
import time
from pathlib import Path
from urllib.parse import unquote, urlsplit

# A symbol, its declaration and an independently chosen use, all one-based.
# File names are relative to the checkout. Use the src directory for Go.
CASES = {
    "django": (
        "pyright-langserver",
        "django/utils/html.py",
        [
            ("_strip_once", 206, "", 229),
            ("smart_urlquote", 244, "", 361),
            ("escapejs", 89, "django/template/defaultfilters.py", 82),
            ("avoid_wrapping", 509, "django/utils/timesince.py", 79),
            ("strip_spaces_between_tags", 239, "django/template/defaulttags.py", 456),
        ],
    ),
    "typescript": (
        "typescript-language-server",
        "src/compiler/path.ts",
        [
            ("isRootedDiskPath", 60, "src/compiler/moduleNameResolver.ts", 2754),
            ("isDiskPathRoot", 69, "src/compiler/resolutionCache.ts", 496),
            ("reducePathComponents", 538, "", 623),
            ("getNormalizedPathComponents", 622, "src/compiler/utilities.ts", 9639),
            ("ensurePathIsNonModuleName", 828, "src/compiler/builder.ts", 1385),
        ],
    ),
    "go": (
        "gopls",
        "net/http/request.go",
        [
            ("validMethod", 857, "net/http/transport.go", 657),
            ("parseBasicAuth", 1006, "", 991),
            ("parsePostForm", 1289, "", 1361),
            ("validCookieDomain", 417, "net/http/cookie.go", 278, "net/http/cookie.go"),
            ("isToken", 140, "net/http/cookie.go", 105, "net/http/http.go"),
        ],
    ),
    "gin": (
        "gopls",
        "utils.go",
        [
            ("assert1", 86, "gin.go", 450),
            ("filterFlags", 92, "context.go", 1067),
            ("nameOfFunction", 132, "debug.go", 35),
            ("joinPaths", 136, "routergroup.go", 291),
            ("resolveAddress", 148, "gin.go", 638),
        ],
    ),
    "fmt": (
        "clangd",
        "include/fmt/core.h",
        [
            ("is_integral_type", 1053, "", 1302),
            ("is_arithmetic_type", 1056, "", 1544),
            ("parse_nonnegative_int", 1341, "", 1383),
            ("parse_dynamic_spec", 1429, "", 1465),
            ("parse_width", 1462, "", 1564),
        ],
    ),
    "rust-analyzer": (
        "rust-analyzer",
        "crates/syntax/src/algo.rs",
        [
            ("ancestors_at_offset", 15, "", 34),
            (
                "skip_whitespace_token",
                52,
                "crates/ide-assists/src/assist_context.rs",
                73,
            ),
            ("non_trivia_sibling", 63, "crates/ide/src/hover/render.rs", 316),
            (
                "least_common_ancestor_element",
                92,
                "crates/ide-assists/src/handlers/remove_unused_param.rs",
                115,
            ),
            (
                "next_non_trivia_token",
                136,
                "crates/ide-completion/src/completions/record.rs",
                106,
            ),
        ],
    ),
    "bevy": (
        "rust-analyzer",
        "crates/bevy_app/src/app.rs",
        [
            ("set_runner", 224, "", 2003),
            ("plugins_state", 233, "", 644),
            ("is_plugin_added", 570, "", 1654),
            ("get_sub_app_mut", 1230, "", 1219),
            ("init_schedule", 1264, "crates/bevy_animation/src/lib.rs", 1344),
        ],
    ),
}


def rpc(proc, method, params):
    msg = {"jsonrpc": "2.0", "method": method, "params": params}
    if not method.startswith("notifications/"):
        msg["id"] = 1
    print(json.dumps(msg), file=proc.stdin, flush=True)
    if "id" not in msg:
        return
    while line := proc.stdout.readline():
        reply = json.loads(line)
        if "id" in reply:
            if "error" in reply:
                raise RuntimeError(reply["error"])
            return reply["result"]
    raise RuntimeError("MCP server disconnected")


def probe(proc, project, root, server, passes, structural, context=False):
    default, source, cases = CASES[project]
    server = server or default
    rpc(
        proc,
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "probe", "version": "1"},
        },
    )
    rpc(proc, "notifications/initialized", {})

    def call(tool, **args):
        arguments = dict(args, root=str(root), server=server)
        reply = rpc(proc, "tools/call", {"name": tool, "arguments": arguments})
        blocks = reply["content"]
        if reply.get("isError"):
            raise ValueError(blocks[0]["text"][:240])
        return json.loads(blocks[0]["text"]), sum(
            len(b["text"].encode()) for b in blocks
        )

    def position(path, number, name):
        line = (root / path).read_text(encoding="utf-8").splitlines()[number - 1]
        prefix = line[: line.index(name)]
        return {
            "path": path,
            "line": number - 1,
            "character": len(prefix.encode("utf-16-le")) // 2,
        }

    def location(uri, span):
        path = unquote(urlsplit(uri).path)
        if os.name == "nt":
            path = path.lstrip("/")
        return Path(path).resolve().relative_to(root).as_posix(), span["start"][
            "line"
        ] + 1

    def locations(rows):
        for row in rows if isinstance(rows, list) else [rows]:
            if "uri" in row:
                yield location(row["uri"], row["range"])
            else:
                yield location(row["targetUri"], row["targetSelectionRange"])

    def edits(data, replacement):
        for doc in data["documentChanges"]:
            for edit in doc["edits"]:
                if edit["newText"] == replacement:
                    yield location(doc["textDocument"]["uri"], edit["range"])

    # Prime one declaration before scoring. A cold language server can return
    # a syntactically valid but empty list while building its workspace index.
    first, number, *_ = cases[0]
    deadline = time.monotonic() + 180
    while True:
        try:
            if call("references", **position(source, number, first))[0]:
                break
        except ValueError:
            pass
        if time.monotonic() >= deadline:
            raise TimeoutError("No reference list during warmup")
        time.sleep(2)

    def probe_one(attempt, name, line, other, use_line, *override):
        path = override[0] if override else source
        other = other or path
        declaration, use = (path, line), (other, use_line)
        target = position(path, line, name)
        caller = position(other, use_line, name)
        named = {"path": path, "name": name}
        text = (root / path).read_bytes().decode("utf-8").replace("\r\n", "\n")
        replacement = name + "Probe"

        def has_source(data):
            return (
                name in data["source"] and data["source"].replace("\r\n", "\n") in text
            )

        checks = [
            ("definition", caller, lambda d: declaration in locations(d)),
            ("references", target, lambda d: {declaration, use} <= set(locations(d))),
            (
                "referencing_symbols",
                target,
                lambda d: any(s.startswith(f"{other}:{use_line} ") for s in d),
            ),
            ("incoming_calls", target, lambda d: use_line in d.get(other, [])),
            (
                "find_symbol",
                {"path": path, "scope": "file", "query": name},
                lambda d: any(
                    s["name"] == name
                    and s["range"]["start"]["line"]
                    < line
                    <= s["range"]["end"]["line"] + 1
                    for s in d
                ),
            ),
            ("read_symbol", named, has_source),
            ("hover", target, lambda d: name in json.dumps(d["contents"])),
            (
                "document_highlights",
                target,
                lambda d: any(s["range"]["start"]["line"] == line - 1 for s in d),
            ),
            (
                "rename_preview",
                dict(target, new_name=replacement),
                lambda d: {declaration, use} <= set(edits(d, replacement)),
            ),
        ]
        if context:

            def full_caller(data):
                return any(
                    edge["from"]["uri"] == (root / other).as_uri()
                    and any(
                        span["start"]["line"] == use_line - 1
                        for span in edge["fromRanges"]
                    )
                    for target in data
                    for edge in target.get("incoming") or []
                )

            def has_caller(data):
                for row in data["context"].get("callers", []):
                    if row.startswith(other + ":"):
                        numbers = row[len(other) + 1 :].split(" ", 1)[0].split(",")
                        if str(use_line) in numbers:
                            return True
                return False

            # Compare a bounded overview with the four independent requests.
            # Full hierarchy data retains more detail than the overview.
            checks = [
                ("read_symbol", named, has_source),
                (
                    "incoming_calls",
                    dict(named, format="full", verify=False),
                    full_caller,
                ),
                (
                    "outgoing_calls",
                    named,
                    lambda d: any(isinstance(t.get("outgoing"), list) for t in d),
                ),
                ("diagnostics", named, lambda d: isinstance(d, list)),
                (
                    "read_symbol",
                    dict(named, context=True),
                    lambda d: (
                        has_source(d)
                        and d["context"]["line"] == line
                        and has_caller(d)
                        and isinstance(d["context"].get("callees"), list)
                        and isinstance(d["context"].get("diagnostics"), list)
                    ),
                ),
            ]
        if structural:
            # Check how the broker uses the server's outline. This is a
            # consistency check, not an independent parser for five languages.
            symbol, _ = call("read_symbol", format="full", **named)
            span = symbol["range"]
            marker = "probe_" + name
            dry = dict(named, dry_run=True)

            def placement(start, end):
                def correct(data):
                    (doc,) = data["documentChanges"]
                    dest, _ = location(doc["textDocument"]["uri"], span)
                    (edit,) = doc["edits"]
                    return (
                        dest == path
                        and name in symbol["source"]
                        and symbol["source"].replace("\r\n", "\n") in text
                        and span["start"]["line"] < line <= span["end"]["line"] + 1
                        and edit["newText"] == marker
                        and edit["range"] == {"start": span[start], "end": span[end]}
                    )

                return correct

            checks = [
                (
                    "insert_before_symbol",
                    dict(dry, content=marker),
                    placement("start", "start"),
                ),
                (
                    "insert_after_symbol",
                    dict(dry, content=marker),
                    placement("end", "end"),
                ),
                (
                    "replace_symbol_body",
                    dict(dry, content=marker),
                    placement("start", "end"),
                ),
                # Every target has a known use outside the declaration. Even
                # a successful dry run is a failure for the deletion guard.
                ("safe_delete_symbol", dry, lambda _: False),
            ]
        for tool, args, check in checks:
            record = {
                "project": project,
                "pass": attempt,
                "server": server,
                "symbol": name,
                "tool": tool,
                "ok": False,
            }
            if args.get("context"):
                record["context"] = True
            start = time.monotonic()
            try:
                data, size = call(tool, **args)
                record.update(bytes=size, ok=bool(check(data)))
                if args.get("context"):
                    info = data["context"]
                    record.update(
                        caller=has_caller(data),
                        declaration=info["line"] == line,
                        callees=isinstance(info.get("callees"), list),
                        diagnostics=isinstance(info.get("diagnostics"), list),
                    )
            except (ValueError, KeyError, TypeError, AttributeError) as err:
                reason = str(err)
                if tool == "safe_delete_symbol" and reason.startswith(
                    "symbol is still referenced"
                ):
                    record.update(ok=True, guard="references")
                elif (
                    tool == "safe_delete_symbol"
                    and reason.startswith("cannot verify deletion")
                    and ('"remaining"' in reason or '"possible_cfg"' in reason)
                ):
                    record.update(ok=True, guard="text")
                else:
                    record["error"] = reason[:240]
            record["ms"] = round((time.monotonic() - start) * 1000)
            print(json.dumps(record), flush=True)

    for attempt in range(1, passes + 1):
        for case in cases:
            probe_one(attempt, *case)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", choices=CASES)
    parser.add_argument("root", type=Path)
    parser.add_argument("--server")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--context",
        action="store_true",
        help="Compare source, hierarchy and diagnostics with one contextual read",
    )
    mode.add_argument(
        "--structural",
        action="store_true",
        help="Run four structural edit dry runs instead of the nine navigation and rename checks",
    )
    parser.add_argument(
        "--passes", type=int, default=1, help="Repeat the same checks in one session"
    )
    parser.add_argument(
        "--binary", default=os.environ.get("STRUCTURED_TOOLS", "structured-tools")
    )
    args = parser.parse_args()
    if args.passes < 1:
        parser.error("--passes must be positive")
    root = args.root.resolve(strict=True)
    with subprocess.Popen(
        [args.binary], text=True, encoding="utf-8", stdin=-1, stdout=-1
    ) as proc:
        probe(
            proc,
            args.project,
            root,
            args.server,
            args.passes,
            args.structural,
            args.context,
        )


if __name__ == "__main__":
    main()
