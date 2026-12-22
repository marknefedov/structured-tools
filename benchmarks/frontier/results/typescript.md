# Independent TypeScript check

On 22 December 2026 I compared three builds on fresh synthetic TypeScript
projects using TypeScript 5.9.3, typescript-language-server 5.1.3 and
Node 24.24.0. No models were involved. The first two builds use the
[benchmark pipe transport](../transport/README.md) because this host
disallows Unix sockets. The final build uses A's file transport unchanged.

| Build | New call after external edit | Broken callers matching tsc | Repaired, both clean | Short refs, preview, default rename |
| --- | --- | ---: | --- | --- |
| e6185f2 with pipes | Seen | 40/40 | Yes | Not tested |
| [5b7ddd2](https://github.com/marknefedov/structured-tools/commit/5b7ddd2ae671beabaa5de39dfdcd1345f5ef131b) with pipes | Seen | 40/40 | Yes | Passed |
| [fdc6402](https://github.com/marknefedov/structured-tools/commit/fdc64029223d7be589013ffc822e7731f820463a) stock | Seen | 40/40 | Yes | Passed |

All three programs returned 80 initial references. A separate Python
process edited an existing consumer while the server was warm. The next
query included the 81st reference at the new location. After restoring
that consumer, I changed the exported function signature. The command
`st check` exited 1, and its 40 error positions matched the standalone
`tsc --noEmit` output by file, line and column. Both exited 0 after the
signature was widened. This test confirms the behavior on this fixture.
It did not reproduce the earlier failure A observed, so it cannot establish
the size of the improvement or coverage across larger workspaces.

On both newer builds `refs -l` printed the expected 80 file and line pairs.
The rename preview left all source bytes unchanged. The default rename
then made exactly 81 replacements across 41 files and the compiler passed.

To reproduce from the benchmark directory, set ST to an absolute binary
path and TS to a directory outside the source checkout. Use a fresh
destination per invocation. Add `--previous` for the older interface.

```sh
npm install --ignore-scripts --no-audit --no-fund --prefix "$TS" typescript@5.9.3 typescript-language-server@5.1.3
PATH="$TS/node_modules/.bin:$PATH" python3 -B review_ts.py "$ST" "$TS/probe"
```

[Probe source](../review_ts.py) · [Python follow-up](review.md)
