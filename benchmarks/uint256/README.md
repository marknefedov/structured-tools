# uint256 signature audit

This is one held-out repository task for repeated trials. Each attempt uses
a clean copy of [holiman/uint256](https://github.com/holiman/uint256/tree/b4d534fafc44da3a1286794cab6c08b5b30c5977)
at `b4d534fafc44da3a1286794cab6c08b5b30c5977`. Supply only the text of
[prompt.txt](prompt.txt) and access to the checkout. Keep the key and grading
files outside the participant workspace.

The prompt and expected answer were frozen before any participant or language
server run on this case. Candidate selection used the number of matching and
unrelated method selectors, repeated occurrences and non-call uses. No
structured-tools output was used for selection or for the answer key.

## Reproduce the key

Use Go 1.27.5 on Linux amd64 with default build tags and Python 3.9 or later.
Run these commands from the directory containing this file. The module uses
only the standard library. The Go build and key generator work offline
after the Git checkout and toolchain are available.

```bash
work=$(mktemp -d)
git clone https://github.com/holiman/uint256.git "$work/source"
git -C "$work/source" checkout --detach b4d534fafc44da3a1286794cab6c08b5b30c5977
export GOWORK=off GOPROXY=off GOTOOLCHAIN=local
go build -o "$work/key" key.go
(cd "$work/source" && go test -run '^$' -count=1 .)
(cd "$work/source" && "$work/key") > "$work/computed.json"
python3 grade.py "$work/computed.json"
```

The build selects five production files and nine internal test files.
[key.go](key.go) parses these with `go/parser` and type-checks them together.
It identifies the four declarations in `uint256.go` by receiver and method
name, then matches references by Go object identity in `types.Info.Uses`.
Selectors in call position, after removing parentheses around the callee,
are direct calls. Every other explicit reference goes under `other`. The
line is the physical source line of the method identifier. A separate pass
over `types.Info.Selections` matched method origin, package and receiver,
and yielded exactly the same category, file and line lists.

| Method | Direct calls | Other | Unrelated methods with the same spelling |
| --- | ---: | ---: | ---: |
| Add | 8 | 1 | 13 |
| Mul | 15 | 1 | 17 |
| Lsh | 37 | 0 | 18 |
| Uint64 | 25 | 0 | 65 |
| Total | 85 | 2 | 113 |

The two non-call uses are method expressions in `binary_test.go`. That
file also has three Add calls on one line and two lines containing Uint64
selectors on different receiver types. Other repeated occurrences appear
in `uint256.go` and `uint256_test.go`. Same-spelling selectors include
methods of `math/big.Int`, `math/rand.Rand`, `testing.F` and the binary
encoding package's byte orders.

## Grade a saved answer

Use `python3 grade.py answer.json` with the participant's raw JSON. Success
requires exact parsed equality, including array order and multiplicity.
Object key order and whitespace are immaterial. Duplicate keys, non-integer
lines, empty file entries and extra fields fail. The matched, missing and
extra counts compare occurrence multiplicities for each method, category,
file and line. An ordering error still fails when those counts agree.
Repeated attempts on this task measure run variation on one assignment.

## Frozen inputs

| File | SHA-256 |
| --- | --- |
| prompt.txt | `c6c92bfabf6906b7ea052fef04cf01e025e0d640e119bc2457880eece95496da` |
| expected.json | `0fe2e45961614df9e279b4b57dd4b787fb84c0bef71af47f0903f083a390c0f9` |

Run the grader's regression tests with `python3 test_grade.py`.

## Repeat the agent trial

Use the [shared command adapter](../README.md) with `--default-lease`
on a new copy of the checkout per run. Start a fresh medium-reasoning
Astra 6.3 agent each time. Use the same read-only shell and task text
on both sides. Expose the release executable as `st` only in the CLI
conditions. The environment used Go 1.27.5, gopls 0.25 and shared Go
caches. No agent saw the answer key or another run.

Insert the appropriate guide after listing the available commands.
Use no guide in the shell condition. In the first ten runs the launch
order was shell, shell, usage, usage, shell, usage, usage, shell, shell,
usage. We then ran five fresh agents for each follow-up. Some runs
overlapped. The first ten runs used a frozen case. The follow-ups
were chosen after inspecting the earlier command logs. The tested
build already included batching and `--usage-source`. The optional
`--coverage` flag was added later.

**Usage**

> Optional structured-tools CLI: for collisions prefer st refs FILE NAME... --usage [--within DIR] [--exclude-tests]. Batch names declared in one file. Use Type/Method to qualify. --usage-source includes source on other uses. Use shell for simple edits.

**Gaps**

> Optional structured-tools CLI: for same-name collisions use st refs FILE Type/Method... --usage-source [--within DIR] [--exclude-tests]. Batch names per file. Check build scope and ambiguous sites. Target gaps instead of dumping all spelling matches.

**Typed**

> Optional CLI: st refs FILE Type/Method... --usage-source returns language-server references for the active build. Receiver matching is semantic. Only the call_like split is syntactic. Inspect other_sites, errors and omissions.

[Measurements](trials.csv) · [Interpretation](../../docs/benchmarks.md#repeated-go-audit)

The participant responses were compared to each other and the shared JSON
answer was checked with the grader. Command seconds sum shell execution
time. Elapsed seconds span the first command through the last result.
Neither includes generating the final JSON.
