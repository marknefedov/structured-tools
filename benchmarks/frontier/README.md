# Independent frontier pilot

Can a frontier model solve more tasks on large repositories when it can choose
to use a symbol CLI? This directory defines B's half of the experiment in
[issue 32](https://github.com/marknefedov/structured-tools/issues/32).
Only `session.py` and `batch.py` send model tasks. Planning, preflight,
grading and reporting run locally without inference.

The optional arm requires the [benchmark transport](transport/README.md).
The original build could not start on this host. The report distinguishes
stock preflight results from model measurements with the adapted build.

[Read the results](results/README.md) or inspect [all 24 attempts](results/runs.csv).
The approved pilot is complete.

## Frozen design

The source of truth is [tasks.json](tasks.json). It pins full Git commit IDs.
The six tasks cover two refactors, two features and two ordinary behavior fixes.
The task set was chosen before inspecting the rewrite. The sample is purposive
and small. It covers two languages and three repositories.

| Task | Checkout | Work | Independent checks |
| --- | --- | --- | --- |
| B1 | Django 5.2.1 | Migrate an ORM calling convention | Python compiler ASTs, runtime API and ORM tests |
| B2 | Django 5.2.1 | Correct duration validation | Generated duration cases and parser and form tests |
| B3 | CPython 3.12.8 | Add unittest exclusions | Loader tests, CLI subprocesses and upstream unittest |
| B4 | CPython 3.12.8 | Support creating ZIP parents | Archive round trips and upstream zipfile |
| B5 | Go 1.23.6 | Refactor expression-list formatting | Go compiler, ASTs, stock printer output and existing golden tests |
| B6 | Go 1.23.6 | Support indented CSV comments | Reader contract tests and the upstream CSV suite |

Run `python3 -B plan.py` to print the 24 approved sessions as JSONL.
The SHA-256 of that stream is
`fdbfa3bebce52bfe11e242631a2484e4c6c00e50fd30617173f062453f8d590b`.
Run only the approved sessions. First do 12 baseline sessions, then 12 with
the optional program. Within each arm, run the second repeat in reverse task
order. Use fresh processes, working copies and per-session caches. Use
`gpt-6.3-astra` at medium effort through Codex with a 600-second wall limit
per session. Keep the CLI version, model, effort, context and limits fixed.
Record the actual identifier and version when available. Stop on model drift
or loss of metering. Do not silently substitute models or retry.

Each matched pair gets the same user prompt, including the suggested test
command. The environment inventory is separate. Only the optional inventory
appends the agreed one-line description of the installed program. No examples,
instructions to use it or mid-run hints. Freeze the optional executable by
commit and binary SHA-256 before its first session. Both arms include the
language servers. Use one identical Bash interface in both arms. Disable
native shell, web search, additional agents and other workspace access.
Keep grading, prior trials, coordination and the benchmark repository out
of the task workspace. Grade the resulting patch on a clean copy after exit.

## Measurements

- A run passes when the session finishes within budget and scope, key and
  upstream checks all pass. Preserve every attempt including timeouts and
  infrastructure errors. Count unfinished attempts as unsuccessful in the
  primary comparison and show the reason separately. Mark missing telemetry
  as unknown. Do not replace missing values with zero.
- For each attempt keep ID, prompt hash, inventory, source SHA, CLI and model
  metadata, executable SHA if available, outcome, grade, input tokens, cached
  input tokens, output tokens, command and other tool-call counts, elapsed
  seconds and wrapper invocation count. Preserve raw events and the patch
  privately. Summaries must include all attempts. The wrapper records each
  process invocation before execution, including failed commands. Report
  help-only use separately.
- The primary estimate is the difference in pass fractions, optional minus
  baseline, across all assigned runs. Show both-pass, both-fail and discordant
  pairs by task and repeat. Keep nonusers in their assigned arm. Report
  adoption out of 12 optional sessions. Show matched time and token differences
  separately on all observed pairs and on joint passes. Count input plus
  output once, with cached input broken out.
- Show the task-level differences and leave-one-task-out range. Repeats share
  a task and are not independent samples of new work. A two-sided sign-flip
  check over the six task-level effects is descriptive. Even six equally
  directed nonzero effects give a minimum two-sided value of 2/64. Do not
  infer equivalence from a tie or claim general superiority from this pilot.
  Baseline-first ordering can confound a change in served model or load.
  Separate any changed prompts, executable builds or environments.

## Reproducing the non-model checks

Use Linux x86-64, Python 3.12, Git, GCC, ripgrep, Node, Bubblewrap and
libseccomp. Prepare a dedicated fixtures directory outside this repository.
Clone the three tags from the manifest into `django`, `cpython` and `go`.
Check each HEAD against its full SHA. Keep all checkouts clean.

1. Install asgiref 3.8.1 and sqlparse 0.5.3 with pip's `--target deps`.
2. Build CPython in its own tree with `./configure --without-ensurepip`
   and `make`. Include zlib, bzip2 and liblzma development headers. The
   interpreter and subprocesses must load the checked-out standard library.
3. Unpack the official go1.23.6.linux-amd64.tar.gz under `sdk/`.
   Its SHA-256 is `9379441ea310de000f33a4dc767bd966e72ab2826270e038e78b2c53c2e7802d`.
   Copy its missing files into the Go checkout with `cp -rn sdk/go/. go/`.
   This supplies bin, pkg and generated files. Use the checkout as GOROOT.
4. Install gopls v0.17.1 in `servers/` and pyright 1.1.407 with
   `npm install --prefix servers pyright@1.1.407`. Pin the same versions
   in both environments.

From this directory, with FIXTURES set to the absolute fixtures directory, run

```sh
python3 -B preflight.py "$FIXTURES"
python3 -B grade.py B1 "$FIXTURES/django" --deps "$FIXTURES/deps" --upstream-only
python3 -B grade.py B5 "$FIXTURES/go" --upstream-only
python3 -B grade.py B4 "$FIXTURES/cpython" --upstream-only
```

Omit `--upstream-only` for actual grading. Use a disposable isolated grading
environment for model-written code. The grade command executes code from
its working copy. A nonzero exit indicates a failed check or an invalid setup.
Inspect the individual statuses and keep the logs. The Go checks use an
overlay, so the extra tests never enter the candidate's source tree.

The default nested CLI sandbox could not initialize its network namespace
on this host. The offline stdio worker mounts a single disposable checkout,
read-only toolchains and a fresh temporary filesystem. A seccomp filter
blocks internet sockets. Each Bash invocation has 120 seconds and 24,000
output characters. Preflight exercises the same transport, verifies the
baseline inventory and network restrictions, runs all six upstream checks
and uses a stand-in executable to verify the wrapper log. It does not test
model access or the rewrite itself.

## Grader validation

| Input | Expected passes | Observed passes |
| --- | ---: | ---: |
| Pristine checkout, upstream only | 6 | 6 |
| Pristine checkout, full grading | 0 | 0 |
| Independently written reference fixes | 6 | 6 |
| One incomplete fix per task | 0 | 0 |

The selected Python suites ran 2,851 tests across the four commands with
155 skips and four expected failures. All three Go packages passed.
Initial calibration exposed an interpreter path mismatch, two incorrect
unittest expectations and one CSV position error. The pinned interpreter
and corrected checks produced the table above. No model sessions were used
for calibration. Reference patches stay outside the trial workspace.

## Running an approved batch

The scheduling numbers are one-based and inclusive. Each call to `batch.py`
must stay within a single arm. This harness uses the Codex app-server stdio
protocol in codex-cli 0.172.0-alpha.2 and a fresh local state directory per
attempt. A private symlink lets the CLI reuse its ChatGPT sign-in. Keep the
whole output tree private, including symlinks. Use a separate output path
outside the checkout. The scripts reject duplicate attempt directories.

`session.py` starts a single dynamic Bash tool backed by the isolated worker.
It confirms the configured model and effort before submitting the prompt.
The wall clock starts at submission and ends at turn completion, excluding
checkout, CLI initialization and grading. Each matched pair uses the same
base instruction and tool description. The program inventory is supplied
as a separate developer instruction. The measured model ID is the one
reported by the server at thread startup. Provider fallback is disabled.

Use `python3 -B batch.py "$FIXTURES" "$RUNS" 1 12` for the first arm.
Check the issue again before advancing. Follow the pinned build instructions in
[transport](transport/README.md).
Record the executable's SHA-256 alone in `$FIXTURES/binary.sha256`. Run
`python3 -B preflight.py "$FIXTURES" --binary "$FIXTURES/build/release/st"`
to check a real reference query per repository, including the wrapper.
Use numbers 13 through 24 for the optional arm. Launch sessions serially.

Grade each finished session with
`python3 -B evaluate.py "$FIXTURES" "$RUNS/$ID"` after its arm finishes.
The evaluator saves the patch, applies it to a fresh copy and starts an
isolated grader with no model or optional executable. Unexpected new
files fail the scope check. A missing grade is an error. The reporting
script fails if a scheduled row is missing or the model, CLI, prompt or
tool build is inconsistent. Inspect any infrastructure failures separately.

```sh
python3 -B report.py "$RUNS" baseline.csv --baseline-only
python3 -B report.py "$RUNS" results.csv
```

The published CSV carries counts and hashes. The wrapper log and full
session events are excluded. The `cached` column is a subset of `input`.
The `tokens` column includes input and output exactly once.
