# Shell and optional CLI on coding tasks

[Results](../../docs/benchmarks.md#coding-with-a-text-budget) · [Per-run data](trials.csv) · [Original plan](plan.md) · [Guides](guides.json)

We ran 72 independent Astra 6.3 agents at medium effort. Each had
offline Bash, Python, Git, ripgrep, Node, TypeScript, Go and the
project tests. An agent could write a script or use a compiler API.
Only the optional arms had the CLI on PATH as `st`. No submission
required a tool call. All arms received the same task and file scope.
A fresh agent solved just one task and shared no history.

| ID | Project | Task |
| --- | --- | --- |
| [gn1](cases/gn1/case.json) | apd | Migrate three methods at 60 typed sites. Preserve unrelated names and examples. |
| [gn2](cases/gn2/case.json) | uint256 | Share a decimal conversion loop, preserving the fast path and fixed-width arithmetic. |
| [gn3](cases/gn3/case.json) | apd | Repair decimal parsing and formatting around exponent boundaries. |
| [gn4](cases/gn4/case.json) | chi | Honor repeated headers, alias vetoes and content negotiation. |
| [pn1](cases/pn1/case.json) | Click | Preserve argument order across options, variadic tails and terminators. |
| [pn2](cases/pn2/case.json) | Click | Add opt-in unambiguous command prefixes, including lazy groups. |
| [pn3](cases/pn3/case.json) | HTTPX | Extract shared send preparation from the sync and async clients. |
| [pn4](cases/pn4/case.json) | HTTPX | Fix multipart framing, stream replay and duplicate fields. |
| [tn1](cases/tn1/case.json) | VS Code | Migrate four methods at 139 sites across 27 extension files. |
| [tn2](cases/tn2/case.json) | Zustand | Extract migration logic without breaking races and synchronous hydration. |
| [tn3](cases/tn3/case.json) | Reselect | Fix reentrant cache eviction, identity and counts. |
| [tn4](cases/tn4/case.json) | Zustand | Repair listener order and nested subscription updates. |

## Count and interpret the runs

The primary comparison randomized task and condition order. The incumbent
was the 0.3.0 source at `98e7edf` (same tree as `91afb0b`). The prototype
preceded the Go receiver fix. The guided follow-up used a revised binary
and a more directive guide. It shares the 3,200-token shell baseline.
The tight phase used the same revised build and guide with fresh paired
agents at half the limit. The two development binaries were local builds.
Use the current build for new trials and label them separately.

Use the [Bash adapter](../trial.py) with default lease, a log per run
and up to 18 rounds. Require a submission, an in-scope diff and a zero
grader exit. Keep tests hidden until submission. The agent sees the task
and allowed files, with root Go files for gn1 and the TypeScript extension
source tree for tn1. Require edits in place without new files. Permit
test edits only when specified. Ask for validation and minimal command
and output text. The submission was the JSON string `"done"`.

Count each command and displayed result separately with `o200k_base`.
Charge the extra prompt tokens for the guide. Enforce the remaining
budget before running a command and clip excess output. No run exhausted
the budget or had a command rejected. Shared prompts, budget notices,
reasoning, context reuse and answers are excluded. The `actions` column
lists attempted subcommands excluding help. A nonempty cell counts once
for adoption even if a command failed. Times sum command execution only.
Compare all tasks in each arm, including non-users. There were no
discordant pass/fail pairs for the planned sign test.

The optional upstream column records a separate check on the 36 Go and
Click patches. Run `go test -short .` (also `./middleware` in chi) or
`PYTHONPATH=src python3 -m pytest -q -p no:cacheprovider tests` for Click.
The Click feature changed the required info dictionary and two existing
tests rejected the new key in every arm. One chi run failed to connect
to localhost during concurrent tests and passed in isolation.

## Reproduce the tasks

Use a disposable Linux environment. Graders execute submitted code and
provide no isolation. Supply clean clones at the [pinned revisions](revisions.json)
in one directory with the listed project names. Install dependencies
and cache modules before going offline. We used Python 3.12.16 with
pytest 9.2.0, tiktoken 0.14.0, Click distribution metadata and HTTPX
dependencies, Go 1.27.5, gopls 0.25.0, Node 24.24.0, TypeScript 5.9.3,
typescript-language-server 6.1.0 and Pyright 1.1.414. Make `tsc`
available on PATH and `typescript` available through NODE_PATH.

Run from this directory. The preparation helper uses local Git objects
and checks the resulting tree against the one seen by the participants.
The original runs used separate working copies with the same trees.
Keep the source directory, history, answer keys and other agents' work
outside the participant environment.

```bash
sources=/path/to/clean/checkouts
work=$(mktemp -d)
python3 case.py prepare gn2 "$work/task" --sources "$sources"
# Give the participant the printed prompt and task working tree.
python3 case.py grade gn2 "$work/task"
```

For each of the 12 cases we checked that the original task fails and
a completed submission passes. The two migration graders use independent
Go and TypeScript compiler identities and compare exact source bytes.
The other cases check behavior and, for extractions, structure. A focused
pass cannot rule out unrelated regressions.

## Replay a migration

The following checks the Go migration without an agent. Set `st` to the
absolute path to the executable. This command sequence edits only the
newly prepared disposable checkout. Preview each rename before applying.

```bash
set -e
work=$(mktemp -d)
python3 case.py prepare gn1 "$work/apd" --sources "$sources"
(
  cd "$work/apd"
  for args in 'bigint.go BigInt/Sign Polarity' 'decimal.go Decimal/Sign Signum' 'bigint.go BigInt/QuoRem DivideRem'
  do
    read -r file name new <<< "$args"
    "$st" rename "$file" "$name" "$new" --keep-comments
    "$st" rename "$file" "$name" "$new" --keep-comments --apply
  done
  git diff --check
)
python3 case.py grade gn1 "$work/apd"
```

With gopls 0.25.0 the three previews selected 33, 15 and 12 code sites.
The filter skipped two, one and two comment edits respectively. Without
the flag gopls also rewrote `(big.Int).Sign` and `(big.Int).QuoRem` in
documentation examples. The default review flagged both lines.

## Replay the commands

The [query list](queries.json) retains one duplicate from the earlier
study. Each command runs three times with a 120-second reuse window.
[Measurements](reads.csv) record median latency, final exit status
and the final combined stdout and stderr token count.

```bash
python3 replay.py "$sources" /path/to/old/structured-tools /path/to/new/structured-tools > new-reads.csv
```

The [log replay](verification.csv) feeds each captured upstream log
through a child of `verify` that reproduces the logged output and status.
The comparison counts raw output, the last four lines and the summary
with the same tokenizer. It also checks for the two known failure
details. The six Click failures repeat one cause. Replaying a captured
log does not measure test runtime, model behavior or billing.
