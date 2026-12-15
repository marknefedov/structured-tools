# Reviewing proposed changes

These two exercises introduce synthetic regressions in real projects.
Both upstream snapshots pass the relevant checks before the patch.
[Results and limitations](../../docs/benchmarks.md#reviewing-proposed-changes)
and [individual measurements](trials.csv) include all 20 attempts.

| Change | Upstream snapshot | Task | Private grading material |
| --- | --- | --- | --- |
| Router helper signatures and header matching | [gorilla/mux](https://github.com/gorilla/mux/tree/db9d1d0073d27a0a2d9a8c1bc52aa0af4374d265) | [Go](mux/prompt.txt) | [Key](mux/oracle.json), [test](mux/invariant_test.go) |
| Selector arguments and probe extraction | [reduxjs/reselect](https://github.com/reduxjs/reselect/tree/8911ef76eece985ba425c3234ac0bdc903b9b0e5) | [TypeScript](reselect/prompt.txt) | [Key](reselect/oracle.json), [probe](reselect/probe.cjs) |

## Reproduce the regressions

Run from the structured-tools repository on Linux with Git, Bash, GNU sed
and tar. We used Go 1.27.5, Node 24.24.0 and TypeScript 5.9.3. Only the
initial fetch requires network access. The Reselect preparation supplies
two ignored declaration files to satisfy the project's Vitest type imports
without installing dependencies. Its source only needs the environment
variable declaration. We ran a focused runtime probe and the source type
check, without the full Vitest suite.

```bash
work=$(mktemp -d)
for project in mux reselect; do
    bash benchmarks/reviews/prepare.sh "$project" "$work/$project"
    bash "benchmarks/reviews/$project/verify.sh" "$work/$project"
done
```

Both verification scripts check the supplied diff and test disposable
copies. Expect intermediate failures. The Go script fixes just the bad
caller, verifies that the upstream suite passes and demonstrates a
remaining repeated-header failure. It then fixes that defect and checks
the whole package. The TypeScript script exercises all four combinations
of the two changes. It compiles the runtime probe separately with
`--noCheck` so type errors cannot mask the behavior change.

To test the CLI directly, install gopls 0.25.0 and typescript-language-server
6.1.0, then run the following in the same shell. Each attempt starts with a
fresh directory and broker. The script compares the exact diagnostic
locations, counts and exit status. It tests only the type errors.

```bash
cargo build --release --locked --bin structured-tools
export STRUCTURED_TOOLS="$PWD/target/release/structured-tools"
for project in mux reselect; do
    python3 benchmarks/reviews/cold.py "$project" "$work/$project" --passes 5
done
```

## Repeat the agent reviews

Give each agent its own copy of the prepared working tree, including
the unstaged changes, plus the corresponding `prompt.txt`. Keep the keys,
other transcripts and verification scripts outside the workspace.
Follow the [read-only protocol](../README.md#participant-instructions)
with the [adapter](../trial.py) and `--default-lease` in both arms. Use Git,
rg, Python and Go or Node with tsc. For the optional arm only, pass
`--binary` and insert this guide after listing available commands.

> Optional structured-tools CLI: st check FILE --uses NAME... checks a definition and files referencing those symbols for type errors. st refs FILE NAME... --usage-source locates typed uses.

Compare each answer manually to the key. Require the changed line, the
affected caller or triggering input and a correct explanation. Count one
finding per root cause. Record any independent unsupported finding as
extra. The executable checks validate the planted defects. They do not
grade the agent's prose.

The 20 Astra 6.3 runs used the initial release build of `--uses` during
development. That build queried references before checking the definition
and had the original wait for TypeScript diagnostics. The cold replays
used the updated code. Repetitions measure variation on two diffs.
The optional arm retains agents that skipped the tool. A guide costs 37
tokens counted separately with `o200k_base`. The two time columns measure
time inside commands and the interval from first command to last result.
Neither includes final answer generation. Some runs overlapped and compiler
caches were shared.
