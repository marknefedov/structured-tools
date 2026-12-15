# Voluntary tool use and review accuracy

[Results](../../docs/benchmarks.md#voluntary-tool-use) · [55 runs](trials.csv) · [200 review answers](answers.json) · [Scorer](score.py)

## What was measured

Forty fresh Astra 6.3 agents at medium effort reviewed synthetic changes
on five public repositories. Each agent saw five independent unstaged
diffs from one project. We used two batches per project in each of four
conditions. Each project had six behavioral regressions and four controls.
The [prompt](prompt.txt) omitted the breakdown. None of the changes is
a claim of a bug in the upstream project.

| Project | Examples of behavior under test | Pinned source, substitutions and answer key |
| --- | --- | --- |
| cockroachdb/apd | Aliasing, rounding, condition flags | [Go](apd/cases.json) |
| go-chi/chi | Route lookup, handler composition | [Go](chi/cases.json) |
| pallets/click | Parameter order, context cleanup | [Python](click/cases.json) |
| encode/httpx | Merging options, redirects, streaming | [Python](httpx/cases.json) |
| reduxjs/reselect | Cache behavior, equality, invalidation | [TypeScript](reselect/cases.json) |

Each condition used a new checkout and independent agent history. The
shell baseline offered Git, rg, Python, Go, Node and tsc. The other
conditions exposed the executable as `st`.

- **Listed** added only `, st (structured-tools)` to the available
  commands. We added this condition after starting the experiment. The
  cases and tested binary stayed fixed.
- **Guided** gave the short optional command descriptions in `GUIDE` in
  [play.py](play.py). Its runner name is `optional`.
- **Automatic** gave the same guide and ran `st impact` once per diff
  before the first decision. It also explained the extra output.

We counted a run as voluntary adoption if the agent attempted a substantive
command. Help, automatic calls and merely receiving results do not count.
The denominator is the number of agents offered the command. Five
judgments from one agent share context. There are ten opportunities per
review condition, not fifty independent tool choices.

Each response is a JSON object with one null or explanation per change.
`score.py` checks verdicts against the case keys. Three additional
graders reviewed anonymized explanations against the hidden probes for
a concrete trigger, cause and consequence. All 120 positive explanations
passed. There were 80 correct nulls. The script cannot grade prose.

## Reproduce the checks

From the repository root with Python 3.12, Git, Bash, Go 1.27.5, Node
and TypeScript 5.9.3 on PATH, run the following. Choose a project and
start with a clean standalone clone. The HTTPX checks require the
[Python dependencies](httpx/requirements.txt) in the active environment.
Reselect uses the existing [offline Vitest declaration](../reviews/reselect/offline.sh).

```sh
python3 benchmarks/behavior/score.py
python3 -m unittest discover -s benchmarks/behavior
(cd benchmarks/behavior && sha256sum --check frozen.sha256)
work=$(mktemp -d)
kit="$PWD/benchmarks/behavior"
project=chi
key="$kit/$project/cases.json"
url=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["url"])' "$key")
pin=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["commit"])' "$key")
git init -q "$work/upstream"
git -C "$work/upstream" fetch --depth 1 "$url" "$pin"
git -C "$work/upstream" checkout --detach FETCH_HEAD
python3 "$kit/suite.py" verify "$project" "$work/upstream"
```

`verify` runs a focused check on both the original and the proposed
version of every case. The expected status is 0 for the original and safe
controls, 1 for an observed regression. Setup failures invalidate the run.
All 100 observed outcomes matched the key. These probes are narrower than
the full upstream suites. A safe control may have untested edge cases.

For a new trial, build the binary and install the relevant server
(gopls, Pyright or typescript-language-server). Use a new folder for each
combination of project, batch (`1:5` or `6:10`) and condition. Run only
trusted commands in an isolated environment. The harness executes arbitrary
Bash. Keep logs, graders, keys, credentials and other trials outside the
participant's workspace. The runner does not enforce that isolation.

```sh
cargo build --locked --release --bin structured-tools
binary="$PWD/target/release/structured-tools"
mkdir "$work/run"
python3 "$kit/suite.py" prepare "$project" "$work/upstream" "$work/run/src" --cases 1:5
python3 "$kit/play.py" "$work/run" listed show --binary "$binary"
# Forward one agent command per round
python3 "$kit/play.py" "$work/run" listed run --binary "$binary" < command.sh
python3 "$kit/play.py" "$work/run" listed answer < answer.json
```

Omit `--binary` in the shell condition and remove structured-tools from
PATH. Tell the agent to inspect only the numbered checkouts, with no
history, network, other agents or outside files. Include the name in the
command list only in the listed condition. Forward the output of `show`
and each `run` verbatim. Each round starts in `src`. Set `PYTHONPATH=src`
for Click or `PYTHONPATH=.` for HTTPX. Use the same dependencies in every
condition. Allow 18 rounds including `show`, with the [shared output
limit](../trial.py) of 19,000 characters per round.

## Separate reference audits

Fifteen more fresh agents each answered one question. Use the four
[VS Code and Kubernetes prompts](../impact/README.md) for `resource-map`,
`text-span`, `cached-response` and `scheduler-heap` plus the
[uint256 prompt and grader](../uint256/README.md). Use `trial.py` with
`--default-lease` and the supplied exact graders. The five questions cover
171 expected positions. Give each question once per shell, listed and
guided condition. Give only the guided group this extra text.

> Optional structured-tools CLI: for common names, st refs FILE NAME... --usage-source [--within DIR] finds typed uses and shows non-call lines. Batch names declared in one file. Use Type/Method for ambiguity. Check the build scope.

## Reading the CSV

Count commands entered by agents and displayed output once each with
`o200k_base`. Count the initial diffs and automatic samples, excluding
the host's generated loop. The standalone instruction differences appear
under `guide_tokens`. Exclude the common prompt, wrapper text, final JSON,
reasoning, caching and history replay. `command_seconds` sums command
time. `elapsed_seconds` spans the first command through the last result.
Neither measures end-to-end time. Trials ran concurrently on shared
hardware. `partial` counts explicit incomplete automatic reports. It
cannot detect missing index entries. Audit scores, times, manual calls
and text totals are recorded measurements. The scorer validates their
shape and consistency but cannot reconstruct them from review answers.

Agent runs used a development binary before the dotted Go lookup and
edited-range fixes. Replaying with a new build tests that build. The
frozen checksums cover inputs and the final harness, including the added
listed condition. The small selected sample, limited shell interface and
perfect baseline constrain conclusions about other work, models or hosts.
