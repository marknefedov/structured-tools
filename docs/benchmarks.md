# Benchmarks

## Coding with a text budget

**Astra 6.3 solved every task with shell alone at both budgets.** We
measured 72 fresh agent runs on the same 12 tasks across eight projects.
These included six repairs, three extractions, two multi-file migrations
and a Click feature. Each agent could use scripts, compilers and tests.
The CLI was optional. Each condition had one run per task.

| Condition | Focused checks | Tried CLI | Measured tokens | Seconds in commands |
| --- | ---: | ---: | ---: | ---: |
| 3,200 limit, shell | 12/12 | — | 30,079 | 68.47 |
| 3,200 limit, existing CLI | 12/12 | 1/12 | 28,351 | 69.46 |
| 3,200 limit, first prototype | 12/12 | 2/12 | 28,696 | 59.61 |
| 3,200 limit, revised CLI and guide | 12/12 | 6/12 | 28,865 | 60.02 |
| 1,600 limit, shell | 12/12 | — | 16,299 | 30.09 |
| 1,600 limit, revised CLI and guide | 12/12 | 3/12 | 16,649 | 32.46 |

The revised condition used **4.0% less** measured text than shell at
3,200 and **1.8% more** than the existing CLI. At 1,600 it used **2.1%
more** than shell. These small differences include runs where agents
never invoked the tool. There are no discordant pass/fail pairs. The
study cannot establish an accuracy improvement or a break-even budget.

The first three rows were the planned comparison. The fourth reused
the first shell comparison after changes to both the guide and the
binary. The last two used fresh agents. Attempts include failed lookups
and exclude help. All tool arms received guidance. For name-only adoption
see [voluntary use](#voluntary-tool-use). The totals count Bash commands,
displayed output and additional instructions once with `o200k_base`.
Model reasoning, context replay, billing and end-to-end time are unknown.
Commands shared machine resources and caches.

In the apd migration the first prototype failed to resolve the requested
Go names. Both revised agents used qualified receivers, then corrected
unrelated `big.Int` examples changed by gopls. The final edits passed
the exact comparison. In VS Code the revised agents also completed a
139-site migration across 27 files, with mixed text savings across budgets.

After the agent trials, a [direct replay](../benchmarks/agent-cli/README.md#replay-a-migration)
with `--keep-comments` passed the apd check with all 60 code edits across
nine files. It skipped five proposed comment edits, including both
unrelated method examples. The default gopls plan required cleanup.
The VS Code replay passed on the first attempt. These are command checks,
so they carry no additional agent scores.

Supplemental Go and Click checks passed on 30 of 36 patches after a chi
retry for a localhost connection refusal. All six Click feature patches
failed two existing exact-dictionary assertions. The task required adding
`allow_abbrev` to that dictionary and excluded test edits. We kept both
the focused results and these failures. Other projects had focused checks
only. See [prompts, graders, pins and measurements](../benchmarks/agent-cli/README.md).

### Reading and verifying

We replayed [39 earlier lookups](../benchmarks/agent-cli/reads.csv)
(38 distinct) on the Linux release build of `43a7353`. The median of three timings per
query, then the median across queries, was **4.32 ms** for `peek` and
**10.06 ms** for the previous `read` with warm reuse enabled. All requests
exited successfully. One file drew a partial-parse warning. Default
`peek` returned 20,233 output tokens with nine clipped requests.
`peek --full` returned 22,201 and `read` 22,401. These are different views
of saved files. A successful lookup alone does not establish equivalence.
Bundling the parsers increased the Linux x64 release binary from 3.84 to
9.16 MB on this machine.

On [37 saved test logs](../benchmarks/agent-cli/verification.csv) including
the retry, `verify` preserved all exit statuses and returned **1,446
output tokens** versus 10,698 raw or 1,342 for the final four lines.
The summary retained the specific field name or connection error in
7/7 failing logs. Four-line tails retained it in 1/7. This is a regression
check on two distinct failures. We adjusted the pytest excerpt using one
of these logs. The agent runs predate that change and the final fixes to
pipe handling, Rust outlines and preview paths.

## Voluntary tool use

We would keep structured-tools optional for frontier agents like Astra
6.3. On this set of small refactors the shell baseline left no room to
raise accuracy. Supplying extra context on every review increased the
amount of text and time in commands. On exact reference audits the
benefit varied by task.

[55 new trials](../benchmarks/behavior/README.md) used fresh Astra 6.3
agents at medium effort. Each review condition covered the same 30
seeded behavioral regressions and 20 safe controls across apd, chi,
Click, HTTPX and Reselect. A reviewer judged five diffs. The separate
audits used the same five questions from VS Code, Kubernetes and uint256
once per condition, with exact grading over 171 reference positions.

| Workload and condition | Correct | Chose CLI | Command + output tokens | Additional instructions | Seconds in commands |
| --- | ---: | ---: | ---: | ---: | ---: |
| Review, shell | 50/50 | — | 33,613 | 0 | 0.81 |
| Review, name only | 50/50 | 0/10 | 33,389 | 60 | 1.02 |
| Review, short guide | 50/50 | 0/10 | 33,325 | 410 | 0.55 |
| Review, automatic sample | 50/50 | 0/10 | 40,385 | 540 | 63.72 |
| Audit, shell | 5/5 | — | 21,461 | 0 | 0.42 |
| Audit, name only | 5/5 | 1/5 | 18,935 | 30 | 3.56 |
| Audit, short guide | 5/5 | 2/5 | 10,149 | 250 | 6.76 |

The closest measure of organic adoption here is the **name only**
condition. Agents saw `st (structured-tools)` in a list of installed
commands. No example or instruction recommended it. We counted a run
with at least one manual command, including an attempted lookup. We
excluded help and all 50 automatically generated calls. These counts
measure behavior in a constrained CLI benchmark. Actual installations
and native MCP clients may behave differently.

Every review condition found all 30 bugs with no false positives.
Independent graders checked the [explanations](../benchmarks/behavior/answers.json)
against the hidden probes. Automatic samples added **20.1%** more text
before instructions. The small differences in the other review totals
came entirely from shell use. The [earlier reviews](#reviewing-proposed-changes)
included type errors and saw guided adoption of 6/10, so task mix matters.

The only unprompted audit user tried `Int.Add` in uint256, then retried
with `Add`. A guided agent used `refs` for the same task and another
for VS Code's `ResourceMap.get`. The first audit took 8,342 shell
tokens vs 517 guided tokens. The second took 4,085 vs 4,338. Other
audits varied despite no CLI use. Keep all [individual runs](../benchmarks/behavior/trials.csv)
in the comparison. One run per audit and condition cannot isolate a
typical saving. We counted commands and displayed output once with
`o200k_base`. Reasoning, history replay, final answers and billing are
unknown. Command timings include cold starts under concurrent load.

### What the samples missed

Eight automatic reports explicitly signaled incomplete results in the
agent experiment. We then changed how the CLI maps deletions and nested
symbols. In a separate cold replay, 41/50 diffs produced examples, eight
Python changes returned no uses and a TypeScript overload stopped with
an ambiguity error. Click's `_split_opt` had callers despite the empty
result. A sample is a starting point for inspection. We also added Go
`Type.Method` lookup and verified all 87 uint256 positions directly.
These replays do not change the original agent outcomes.

### Smaller models

The [Qwen3 4B Instruct 2507 pilot](../benchmarks/qwen/README.md) showed
a narrower accuracy gain. On 20 one-action Rust renames, correct edits
rose from 7 to 15 with `rename_symbol` available. On seven names with
unrelated call matches the result was 0 vs 6. Total model tokens rose 3%.
On Python tasks tokens rose 54% and the extra two successes came from
ordinary reads. The pilot used v0.2.0 and different tasks and budgets.
It supports trying semantic renames on ambiguous names. We have no
matched cross-model estimate of how the benefit changes with model size.

## Reviewing proposed changes

We gave Astra 6.3 two proposed refactors to review. Each introduced a
compile failure in unchanged code and an independent behavior change.
In gorilla/mux a header match lost the ability to match later values.
In reduxjs/reselect a memoization probe ignored a custom comparator.
These defects were seeded in disposable checkouts. We verified each
against the original source and isolated the behavior change from the
build failure. The [trial kit](../benchmarks/reviews/README.md) includes
the patches, prompts, executable checks and grading rules.

Five fresh reviewers per project and arm all found both root causes
with the correct changed lines and supporting evidence. Manual grading
found **20/20 expected findings and zero extras in each arm**. These
are four distinct defects repeated five times. With shell already at
100%, these tasks cannot establish an accuracy improvement.

| Project | Used CLI when offered | Median shell tokens | Median optional tokens | Median change | Total seconds in commands, shell → optional |
| --- | ---: | ---: | ---: | ---: | ---: |
| mux | 1/5 | 2,421 | 2,575 | +6.4% | 0.84 → 1.48 |
| reselect | 5/5 | 4,917 | 4,578 | −6.9% | 4.88 → 14.87 |

Across [all 20 runs](../benchmarks/reviews/trials.csv), command and
displayed output text rose from 36,367 to 37,325 tokens (+2.6%) when
we offered the CLI. Charging the guide once per optional run raises the
total to 37,695 (+3.7%). The largest Go run (5,562 tokens) skipped the
tool. Dropping non-users would bias the comparison. Time in commands
rose from 5.72 to 16.35 seconds. We have no provider token counts or
end-to-end costs. For a small project with a quick compiler, start
with the usual checks. Inspect runtime invariants separately.

### Checking affected files directly

Can the CLI find a type error when only the definition is named?
We changed the return type of `total` without breaking its own file.
We alternated valid, broken and repaired signatures five times per
mode and language using a warm server. Each language had a single
untouched caller. The benchmark checks the precise error position,
exit code, file count and server process identity.

| Server | Definition only, errors found | With `--uses total` | Median ms on broken edit, definition → both files |
| --- | ---: | ---: | ---: |
| gopls 0.25.0 | 0/5 | 5/5 | 3.5 → 5.7 |
| Pyright 1.1.414 | 0/5 | 5/5 | 11.7 → 281.2 |
| typescript-language-server 6.1.0, TS 5.9.3 | 0/5 | 5/5 | 368.7 → 745.7 |

All 30 clean or repaired `--uses` invocations were clean. Checking only
the definition cannot report errors outside it. This comparison measures
scope and time. A project compiler can find these errors too. When you
know both paths, passing them explicitly avoids the reference query.

The agent runs used a development build. Later testing exposed two
misses. Pyright could bind a use to an older definition, so we now
refresh the edited file before looking up uses. A cold TypeScript server
could send an empty syntax report while types were pending. We give
that first report [more time](mcp.md#checking-manual-edits). It remains
a bounded wait. After both changes, the table above and five fresh
replays of each review patch passed. Each replay found the one Go error
or both TypeScript errors. These checks cannot detect the runtime bugs.

```sh
cargo build --release --locked --bin structured-tools
export STRUCTURED_TOOLS="$PWD/target/release/structured-tools"
python3 benchmarks/check.py all --uses --passes 5
```

## Repeated Go audit

We froze [one new task and a compiler-derived answer key](../benchmarks/uint256/README.md)
before testing the tool on it. Astra 6.3 had to distinguish four methods of
`uint256.Int` from 113 other uses of the same names. All 20 agents returned
the same correct answer, including all 85 calls and two method expressions.
The CLI was optional, with a guide, and all 15 agents offered it used it.

| Five runs each | Median text tokens | Q1–Q3 | Mean | Median with guide | Median seconds in commands | Median first command to last result |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shell only | 1,163 | 969–7,470 | 3,843 | 1,163 | 1.09 | 13.47 |
| CLI with `--usage` guide | 1,279 | 581–3,541 | 1,963 | 1,333 | 0.64 | 4.61 |
| Follow-up asking to check gaps | 5,234 | 4,341–5,856 | 5,154 | 5,285 | 0.73 | 10.95 |
| Follow-up explaining typed references | 913 | 784–5,152 | 2,576 | 957 | 0.71 | 4.62 |

In the first comparison the CLI **increased the median by 10%** and
**reduced the mean by 49%** before guide costs. Three shell agents wrote
Go type checkers. Two read long text searches. The CLI returned the
correct positions in the first round, but every agent searched again.
A shorter mean here depends on a few expensive shell runs.

We then varied the guidance on the same task. The first follow-up
prompted broad checks in all five runs. The second explained that the
server resolves references while the tool classifies likely calls by
syntax. Its median including the guide fell 17.7% below shell, but two
agents still used over 5,000 tokens. These follow-ups reuse the shell
baseline and are exploratory. We cannot isolate the effect of inline
source from the wording or claim a general advantage.

[Raw counts](../benchmarks/uint256/trials.csv) include separate command and
output text, each counted once with `o200k_base`. Quartiles use inclusive
interpolation. Elapsed time excludes initial planning and final generation.
No provider usage, cache or reasoning counters were available.

## CLI and MCP replay

[Replay script](../benchmarks/surfaces.py) · [Run instructions](../benchmarks/README.md#cli-and-mcp-replay)

We replayed the same four single-symbol queries for `Set` and `Cmp` on
two receiver types in cockroachdb/apd with gopls. Every batch matched
all 226 expected direct call positions, including repeated lines.
These are five timed **tool replays** per configuration, independent
of the agent trials. Each warm configuration first completed a checked
priming batch. The CLI used its new default 60-second lease.

| Four queries per batch | Priming batch | Median | IQR width | Request + response tokens |
| --- | ---: | ---: | ---: | ---: |
| CLI, fresh broker per command | — | 1,621 ms | 198 ms | 50 + 691 |
| CLI, reused broker | 399 ms | 51 ms | 3 ms | 50 + 691 |
| Persistent `--agent` MCP | 391 ms | 49 ms | 36 ms | 108 + 691 |

Go and OS caches were shared. The cold row pays four server starts. A
fresh session using the default CLI pays one start in its first batch.
Warm times exclude startup. MCP setup also transferred 65 instruction
tokens and 1,565 for the compact `tools/list` result including its wrapper.
The earlier binary needed 63 + 1,437 initially, then a 12-token load
request, a five-token reply and a refreshed 1,665-token catalog. A client
may send only changed schemas to the model. The replay counts command
text and stdout or MCP call parameters and content, excluding RPC framing.
This gives no estimate of provider charges or agent success over MCP.

## What retrieval studies show

A language server answers which declarations and references belong to
a symbol in a build. Embedding search ranks related code for a query.
For a question with no identifier it may help discover where to start.
A ranked list alone cannot certify that a refactor covers every use.

| Study | Comparison and limits |
| --- | --- |
| [Xu, LSP vs grep](https://github.com/agentconnect-md/lsp-vs-grep-token-study) | In a preliminary Claude study, looking up named symbols cost 6% more tokens on Opus and 118% more on Sonnet. In the noisy Hono reference task, the study reported a 0.246 F1 gain and 12% fewer tokens. |
| [Braintrust, 30 Django tasks](https://www.braintrust.dev/evals/behavior-vs-output-scoring) | Sonnet 4.5 passed target tests on 87% of tasks with normal tools and 70% with vector-only discovery enforced. The restriction also disabled normal search and read tools. Intervals overlapped widely. |
| [Chen et al., CodeGrep, Table 3](https://aclanthology.org/2026.realm-1.80.pdf) | Across 500 SWE-bench Verified instances, adding Jina retrieval to OpenHands with Qwen3-30B left the solve rate at 25.8%. Mean downstream tokens on each arm's resolved issues fell from 631K to 587K. |
| [Cursor, 2025 experiment](https://cursor.com/blog/semsearch) and [July 2026 follow-up](https://forum.cursor.com/t/what-do-you-think-about-cursor-removing-the-codebase-indexing-settings/165899/5) | Cursor initially reported 12.5% better internal Q&A accuracy on average with optional semantic search. It later switched to indexed grep and file reads, saying newer models gained little from separate embeddings. The follow-up gives no paired scores. |
| [Repo-Premium](https://arxiv.org/abs/2611.20455) | In file ranking, lexical retrieval benefited from adding likely identifiers. It matched dense retrieval in the Python pools after that expansion. This was a retrieval benchmark. |

Keep text search available for unique names, strings and configuration.
Use typed references for common names and competing receivers. Verify
changes with tests and type checks. These experiments do not establish
a repository-size threshold, or a head-to-head advantage over embeddings.
A useful comparison would offer the same shell in every arm, vary optional
typed and vector search independently, and include both vague questions
and exact audits. Charge indexing, catalog, model usage and verification
to each arm separately.

### Rechecking the optional LSP comparison

We recomputed the following results from [Xu's Opus 4.8 logs](https://github.com/agentconnect-md/lsp-vs-grep-token-study/tree/2da85f26f9fb6c8ea0eea99154d9194523413161/harness/runs)
using [reference_study.py](../benchmarks/reference_study.py). These are
144 published episodes across 16 targets, three repetitions and three
tool choices. They used a different harness and language server tools.
Token deltas compare each choice’s mean reported tokens with grep.

| Repository | Grep F1 | LSP F1 | LSP tokens | Both available F1 | Both available tokens | Used both searches |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Requests | 0.706 | 0.778 | +18.5% | 0.706 | +19.1% | 14/15 |
| Remeda | 0.774 | 0.774 | +16.1% | 0.774 | +6.1% | 12/15 |
| Hono | 0.451 | 0.697 | −11.6% | 0.483 | +29.2% | 17/18 |

The Hono result changes substantially when grep remains available.
In 43 of 48 optional episodes the agent used both `search_text` and
`find_references`. These traces show co-use. They cannot isolate the
cost of redundant checks from differences in prompts and tool schemas.

Each choice got only 3/48 exact matches against the study's key. Its
[grader](https://github.com/agentconnect-md/lsp-vs-grep-token-study/blob/2da85f26f9fb6c8ea0eea99154d9194523413161/harness/ref_task.py)
asks for calls but counts server reference lines after excluding the
definition line. Imports and callbacks can be references without being
calls. That makes F1 against this key a limited test of call accuracy.
The study sums reported input and output tokens. Our local command
counts use a different metric.

To reproduce, clone the data and run this repository's summarizer. It
checks the log hashes, model and target counts, and reads only the logs.

```sh
git clone https://github.com/agentconnect-md/lsp-vs-grep-token-study.git study
git -C study checkout --detach 2da85f26f9fb6c8ea0eea99154d9194523413161
python3 benchmarks/reference_study.py study
```

## Six-repository agent trials

The strongest result was for **impact audits**. With the optional CLI,
Astra 6.3 returned the same 310 references using 11,226 command and output
tokens versus 24,388 with shell alone. Across all six repositories, both
arms passed 11/11 original tasks. Additional type checks caught a problem
in both Click patches. We have no evidence here of a higher overall solve
rate.

[Per-run counts](../benchmarks/trials.csv) · [Trial instructions and runner](../benchmarks/README.md) · [Edit graders](../benchmarks/edits/README.md) · [Impact and comprehension keys](../benchmarks/impact/README.md)

| Assignment | Shell | Guided | Guided command used | Original checks passed by both |
| --- | ---: | ---: | --- | --- |
| Click choice descriptions | 7,473 | 6,515 | read, check | 12 behavior checks, default suite |
| chi allowed methods | 10,571 | 10,060 | read | 7 top-level tests, full suite |
| Zustand abortable subscriptions | 6,118 | 5,140 | none | 18 runtime tests, strict types |
| Kubernetes ReplicaSet state | 2,781 | 2,347 | read | 14 answers |
| VS Code stream cancellation | 2,957 | 2,481 | read | 12 answers |
| Kubernetes scheduler Delete | 4,217 | 748 | refs | 11 calls |
| VS Code ResourceMap.get | 5,002 | 3,807 | refs | 21 calls |
| VS Code Range.fromTextSpan | 1,838 | 1,763 | refs | 26 calls and 3 callbacks |
| VS Code CachedResponse.execute | 2,848 | 523 | refs | 23 calls |
| apd Set | 4,190 | 980 | refs | 105 calls |
| apd Cmp | 6,293 | 3,405 | refs | 121 calls |
| **Total** | **54,288** | **37,769** | **10/11 adopted** | **11/11 tasks** |

### Interpreting the comparison

Each pair used two fresh medium-reasoning agents. The treatment included
an optional CLI **and** a 67-token guide. No first lookup was required.
The normal shell, compiler access and response limits were the same.
Each command and its visible result counts once using `o200k_base`.
Including the guide for every task gives 38,506 versus 54,288 tokens
(29.1% less). Removing the shell-only Zustand pair gives 32,629 versus
48,170 before prompt costs (32.3% less). On just the two edits where
Astra used the CLI the difference was 18,044 to 16,575 tokens. These small
differences could be variation between runs.

The guided agents had the standalone executable with a cold broker at the
start of each run, 240 seconds of reuse within it, and shared host build
caches. Time inside commands rose from 48.9 to 119.7 seconds, mostly in
Kubernetes (0.04 to 68.0 seconds across two tasks). Rounds fell from 41
to 40. Concurrent workloads affected timings. No CPU, RAM, reasoning,
billing or replay-adjusted savings can be inferred. There was no MCP
catalog in the prompts. The current native `--agent` catalog and guide add
1,638 tokens, including `references`. Charging that once for each of 11
separate sessions would exceed the observed savings. Actual MCP clients can cache and present schemas
differently.

These were development experiments. Tasks, languages and builds were
selected over time. One pair per task, several tasks within a single
extension and prior inspection of some cases limit generalization. The
310 references are expected positions, not 310 independent trials.
The two agent arms share the same task and output format. For three VS
Code audits that format matches the CLI's JSON. The earliest five tasks
ran with the first `read` and `check` implementation. The six impact
audits used the TypeScript startup fix, before the Go receiver path fix.
Repeat runs below are separate. No historical run was replaced.

### Adoption and follow-ups

- On the first five tasks the bare command list prompted use on 1/5,
  versus 4/5 with the decision rule. Listed, guided and shell totals
  were 30,734, 26,543 and 29,900 tokens before guidance. On the first
  three edits, a separate pair of commands (`refs`, `calls`) from
  `fd50e81` went unused in all three trials (24,035 tokens). The same
  shell controls were reused across these comparisons.
- All four original Click attempts passed the hidden behavior checks.
  All four introduced a mypy TypedDict error and reduced Pyright's
  public type completeness from 100% to 99.6%. File diagnostics missed
  these project checks. In a separate pair with typing tools installed
  and those two checks requested, both passed (9,262 → 9,359 tokens).
  Runtime annotation resolution still failed on the guided patch.
  Two Pyright 1.1.408 lookups timed out, accounting for about 131 seconds.
  The fixed headless client now reads both targets with 1.1.408 and
  1.1.414. This was a tool replay, not a rescore of the agent.
- An exploratory Zustand probe aborted inside the selector or equality
  function. Three patches delivered the current update and one suppressed
  it. All suppressed later updates. The prompt left the in-progress
  delivery ambiguous. The probe does not alter the original score.
- Both apd agents first tried `Type/Method` on gopls names such as
  `(*BigInt).Set`. We added that spelling and repeated both guided tasks.
  Both stayed exact. The combined count rose from 4,385 to 5,399 tokens
  as one agent read additional source. The direct errors disappeared.

### Cold reference and diagnostic checks

The original TypeScript auto-routing could answer semantic requests
from a syntax-only project before the configured project loaded. On
three cold starts per case, `ResourceMap.get` returned 0/21 and
`Range.fromTextSpan` returned 3/29, each with a successful exit.
Disabling the syntax server in the headless default gave exact results
on all six repeats. A third target, `CachedResponse.execute`, was held
back from the change. It returned 23/23 positions. A final optimized
replay also matched all four live audit keys, including Kubernetes.
An earlier Kubernetes startup timed out at 48 seconds before a retry
succeeded. A short query can still be expensive on an unindexed project.

`python3 benchmarks/check.py all --passes 2` checks a manual change to
a return type on an already-warm server. It verifies the error appears
in the untouched caller, disappears on repair and is reported in either
file order. All 36 calls passed across gopls, Pyright and TypeScript.
Median times by phase and order ranged from 4.8–21.8 ms, 13.8–25.9 ms
and 729–1,200 ms respectively. These small local fixtures exclude startup.

## Optional reference queries

In seven paired assignments, **Astra 6.3 passed 7/7 either way**. Four
impact reviews saved 5,835 command and result tokens together (34.5%).
The two API refactors cost 763 more (13.4%). The remaining difference came
from two shell-only solutions to a local bug. The agent offered tools
skipped them on that task. Excluding that pair leaves a 22.5% reduction
across the six assignments where the agent used the tool.

| Task | Shell tokens | Optional tools | Change | Shell rounds → optional | Checks passed by both |
| --- | ---: | ---: | ---: | ---: | --- |
| Godot `angle_to` | 2,879 | 1,806 | −37.3% | 3 → 2 | 32 calls |
| Godot `intersects_segment` | 4,093 | 1,987 | −51.5% | 2 → 2 | 29 calls |
| Godot `get_center` | 5,429 | 4,326 | −20.3% | 3 → 2 | 86 calls |
| Go position lookup audit | 4,499 | 2,946 | −34.5% | 5 → 2 | 80 calls |
| Go API migration | 3,740 | 4,009 | +7.2% | 7 → 4 | 14 calls migrated |
| Go out-of-range fix | 5,337 | 3,935 | −26.3% | 6 → 5 | Regression and boundary tests |
| TypeScript compiler refactor | 1,948 | 2,442 | +25.4% | 3 → 3 | 21 exact changes |
| **Total** | **27,925** | **21,451** | **−23.2%** | **29 → 20** | **7/7 tasks** |

### Costs and limits

Each run used a fresh medium-reasoning Astra 6.3 agent. Both arms had
the same normal shell, Git, ripgrep, scripting and relevant compiler
access, 14 shell rounds and 19,000 visible characters per round. The
optional arm could run `st refs FILE NAME` or add `--source` through a
shell adapter to a warm MCP session. The guide suggested trying references
first for shared names. Agents could choose their own strategy. All six
adopters used `references`. None used semantic writes. A round could run
many commands, including several lookups. The [usage split](mcp.md#reference-views)
was added after these seven pairs.

Each command and its visible output count once with `o200k_base`. Adding
the 450 tokens of tool-specific instructions across the optional prompts
leaves **21.6% less** measured text. No MCP catalog was sent to these
agents. At the time, the native `--agent` catalog and guide added
1,409 tokens and the `references` schema added 229 when loaded. The
1,638-token setup cost per fresh session would erase the 5,072-token
saving across the six adopting runs.
No billed usage, reasoning, history replay or cache data was available.

First command to last result summed to **109.4 s → 72.7 s**, excluding
indexing, initial planning and final answers. Time inside commands rose
from **5.0 s to 13.6 s**. Machines were shared. Neither number measures
CPU time. These selected tasks have one pair each. A tie at full accuracy
cannot show that the tool prevents agent mistakes. We discarded pilot
comparisons after finding that the shell wrapper passed an exhausted
pipe to commands such as `rg` with no path. All seven pairs above used
fresh agents and disconnected stdin (`subprocess.DEVNULL`).

The exact historical adapter and complete prompts and keys were not
archived. The following notes describe the assignments. Use the
[new trial kit](../benchmarks/README.md) for executable measurements.

### Repeating the mixed assignments

For each impact review, ask for a map from receiver and method to files
and one-based call lines. Count a repeated number for each additional call
on that line. Exclude declarations, registrations, strings, comments,
callbacks and unrelated receivers. Require the exact multiset per file.

- Use the [pinned Godot checkout](#godot-c-engine-audit). Search tracked
  C++ files outside `thirdparty/`. For `angle_to`, use Vector2, Vector3
  and Quaternion across `.cpp` and `.h` including tests. For
  `intersects_segment`, use AABB, Plane, Face3 and Rect2 across `.cpp`
  including tests. For `get_center`, use AABB, Plane, Rect2 and Rect2i
  across `.cpp` and `.h` excluding `tests/`. Check against all textual
  matches and receiver declarations. For example, the two expressions at
  `editor/scene/3d/path_3d_editor_plugin.cpp:191` both use Vector3.
- For Go 1.27.5 copy the top-level production Go files of `go/token`,
  `go/ast`, `go/parser`, `go/scanner`, `go/printer` and `go/format` to a
  `sample.org/go` module, plus `token` tests except `example_test.go`
  and `position_bench_test.go`. Rewrite imports among those packages to
  the module path and run `gofmt`. Audit `File.Pos`, `File.Offset`,
  `Pos.IsValid` and `Position.IsValid`, including tests.
- In separate copies, remove `File.Position` and migrate its callers to
  `PositionFor(..., true)` while preserving `FileSet.Position`, or fix
  extreme negative `Pos` values mapping to the end of a file. Run
  `go test ./...`. The migration check allows spacing within the updated
  expression and a related comment correction. For the bug, require the
  new test to fail on the original code. Separately check offsets for
  `math.MinInt`, values near it, normal bounds, `math.MaxInt`, `NoPos`
  and debug-mode panics.
- Use `src/compiler`, `src/tsconfig-base.json` and `package.json` from
  TypeScript `c63de15a992d37f0d6cec03ac7631872838602cb`. In
  `src/compiler/program.ts` rename the directly nested `createProgram`
  functions `getSourceFile`, `getCommonSourceDirectory` and `getTypeChecker`
  to `lookupProgramSource`, `computeProgramDirectory` and
  `ensureProgramChecker` respectively. Compare file bytes, including
  expanded public shorthand keys, shadowed names and CRLF. No build.

### A repeated Go check

We then ran three fresh pairs on a different task. In Go 1.27.5 on Linux
amd64, find all direct `Mul` and `Quo` invocations on `*Int`, `*Rat` and
`*Float` in `math/big`, including internal tests and excluding `big_test`.
All six agents matched the **71 calls** in the independent `go/types` key.
Two shell agents built their own analyzers. The tool agents read references
from other packages, then searched again to separate calls from callbacks.
After adding `--within` and `--usage`, three more fresh agents repeated
the task against the same shell controls. All three matched the key.

| Workflow | Command and result tokens by run | Sum | Median | Sum of first command to last result |
| --- | --- | ---: | ---: | ---: |
| Shell | 4,631 / 1,203 / 920 | 6,754 | 1,203 | 35.5 s |
| Optional references | 2,908 / 2,946 / 2,559 | 8,413 | 2,908 | 18.0 s |
| Optional scoped usage | 2,661 / 1,199 / 2,379 | 6,239 | 2,379 | 22.6 s |

Scoping cut total tool text 25.8% from the initial tool run. The new
total was 7.6% below shell, but the median was higher. Each scoped
prompt added 75 instruction tokens. This is a repeat on a known case,
so keep it separate from the seven-task result.

From the Go toolchain's `src` directory, an example query is
`structured-tools refs math/big/rat.go '(*Rat).Mul' --root . --within math/big --usage`.
Check any `other` sites and the package names. From this repository,
run `go run benchmarks/go_calls.go` to print the key, or pass an answer
file as a final argument to grade it. Use JSON with `Int.Mul`, `Int.Quo`
and the corresponding keys for Rat and Float. Each value maps bare file
names to arrays of line numbers. Keep the key outside the agent workspace.

## Astra with and without structured-tools

**Use structured-tools selectively.** Astra 6.3 needed less command and
result text for workspace-wide Rust tasks. Shell search was cheaper for
the three sets of directory-scoped questions. Final patches were identical.
The tasks, search scopes and servers differ, so language alone cannot
explain the difference.

| Assignment | Shell tokens | Start with tools, then verify | Exact results, shell → tools |
| --- | ---: | ---: | --- |
| Bevy callers | 11,356 / 7,668 | 5,241 | 15/16 and 16/16 → 16/16 |
| rust-analyzer callers | 5,508 / 6,259 | 3,939 | 16/16 both times → 16/16 |
| Django callers | 1,468 | 2,042 | 8/8 → 8/8 |
| TypeScript compiler callers | 1,548 | 1,888 | 8/8 → 8/8 |
| Go `net/http` callers | 751 | 1,135 | 8/8 → 8/8 |
| Bevy renames | 8,323 / 8,119 | 6,050 | 172/172 both times → 172/172 |
| rust-analyzer renames | 3,113 / 2,081 | 1,691 | 52/52 both times → 52/52 |
| Django renames | 2,075 | 1,691 | 25/25 → 25/25 |
| Gin renames | 1,709 | 1,419 | 24/24 → 24/24 |
| TypeScript renames | 1,277 | 2,281 | 34/34 → 34/34 |

The [README totals](../README.md#does-it-help-a-coding-agent) average the two
Rust shell runs. For navigation, the reduction was 40.4% against the average
and 34.1% against the fully correct shell run. The only miss was a partial
line list for `App::get_sub_app_mut`. Across the two Rust projects the sum
of first-command to last-result times increased from 36.7 to 43.9 seconds
for navigation and 24.7 to 39.8 seconds for editing. These timings exclude
index startup, initial planning and final answers. Hardware was shared.

### How the agents were tested

Each assignment used a fresh Astra 6.3 agent at medium reasoning. Both
groups could run shell commands, Git, ripgrep and scripts, with up to 14
rounds and 19,000 visible characters per round. The second group started
with `incoming_calls` or `rename_symbol` through a shell wrapper over live
MCP that accepted batches. Servers were already running. The agents
could then check and correct their work with any allowed shell command.
On four other Rust assignments where the tools were optional, only one
agent invoked them.

We counted each command and its visible output once with `o200k_base`.
This excludes instructions, catalog loading, client framing, repeated
history, caching, reasoning and final answers. It measures the amount of
text exchanged with tools. It cannot establish billed token savings,
an accuracy advantage across models, or typical performance in an IDE.

The Rust agent runs used [a3fd048](https://github.com/marknefedov/structured-tools/commit/a3fd048faae740f4af695f1a2926aece4899fdc5),
before automatic source checks. Bevy navigation used four features selected
after earlier misses. In a separate default-feature trial, Astra used
source searches to recover the omissions and got 16/16 with 6,033 tokens.
The other languages used the new checks before the final change to scan
the source subtree first. These are small, selected batches with one run
per condition outside the repeated Rust controls.

### Repeating the agent tasks

Keep the [navigation key](../benchmarks/navigation.csv) and
[edit key](../benchmarks/renames.csv) outside the agent's checkout.
Use the revisions below and a fresh checkout for each assignment.

- **Navigation.** Give the agent the target names and defining files. Count
  distinct direct call lines (path plus one-based line) and files. Include
  aliases. Exclude declarations, comments, strings, unrelated names and
  functions passed as values. For Rust include all tracked Rust source,
  tests, examples and conditional code. Also ask for the exact call lines
  in each specified file. See [the Rust targets](#how-to-repeat-the-comparison).
- **Scoped navigation.** Ask for the declaration line instead of the
  specified file's call lines. For Django use `django/utils/html.py` and
  search `django/**/*.py`. For TypeScript use `src/compiler/path.ts` and
  `src/compiler/**/*.ts`. For Go use `request.go`, `cookie.go`, `http.go`
  and `server.go` in `net/http` and search only that directory's non-test
  Go files. All three values must match the source key for a point.
- **Editing.** Give only the four name pairs per project and the defining
  files (Gin uses `utils.go`). Update all uses in tracked source, including
  imports, tests and examples. Preserve comments, strings, unrelated names,
  whitespace and line endings. Each listed line has one substitution. We
  compared the entire changed file set and file bytes against those edits.
  Scores count substitutions. This did not test compilation or runtime behavior.

### What the automatic checks found

In a separate replay, default rust-analyzer results contained 316 of 323
expected call lines. The [review block](mcp.md#reviewing-possible-omissions)
flagged all seven missing Bevy lines and one unrelated `SubApp` method.
The four targeted features restored 323/323, with the same extra warning.
For the Rust renames, the server covered 221/224 changes. The review
flagged all three missing edits along with unrelated text. The agent
editing scores above include manual corrections.

The TypeScript rename missed uses in `src/harness/vpathUtil.ts` and
`src/testRunner/unittests/paths.ts`. A source-first replay flagged both
files, including one string that should stay unchanged. It reported a
partial scan on this checkout of over 74,000 tracked files. Review matches
are candidates for inspection. They never add edits.

## Optional tool trials

We gave fresh Astra 6.3 agents the same shell and round limits as above.
The optional arm described the available commands, included a usage example
and let the agent choose its approach. It used a shell wrapper over live
MCP. This tests voluntary selection after discovery. A client that hides
tool descriptions may behave differently. All counts below cover commands
and visible results once, using `o200k_base`.

| Assignment | Shell only | First prototype | Revised build |
| --- | ---: | ---: | ---: |
| TypeScript casing review | 4,096 | 2,837 (−30.7%) | 3,395 (−17.1%) |
| Gin bug fix, helper extraction and regression test | 2,490 | 4,059 (+63.0%) | 3,098 (+24.4%) |

Each cell is one independent run. Both optional agents on each task used
`read_symbol` with context. The first Gin agent also used `extract_function`.
The second edited manually after the contextual read. Agents repeated
some searches and read overlapping code. The comparison cannot isolate
the effect of any single tool or establish lower billed usage.

- **Review.** In the pinned TypeScript checkout, assess replacing
  `getNormalizedAbsolutePathWithoutRoot` with `getNormalizedAbsolutePath`.
  All three agents identified `findSourceFileWorker`, its cache, inclusion
  and option checks, the redirected declaration path fallback, and the
  false positive for drive-letter case. For `C:/lib/x/../y.ts` and
  `c:/lib/y.ts`, both rootless strings are `lib/y.ts`. Changing the
  basename to `Y.ts` still matters.
- **Repair.** Isolate Gin's `path.go` in a Go module. In the initial
  detection loop in `removeRepeatedChar`, change `s[i-1] == char` to
  `s[i-1] == '/'`. Start with a slash-only test. Ask for the cause, a
  named private detector, preservation of the fast path and lazy buffer,
  and a regression test that fails before the fix. All three agents
  demonstrated that failure and passed `go test ./...` afterward. We
  independently compared each patch to a byte-by-byte reference on all
  4,096 six-byte strings over `/:ab` plus empty, Unicode and two long
  inputs, for each of the four target bytes. All 16,400 cases per patch
  passed. We tested the isolated file. The full Gin suite was outside this trial.
- **Preview cost.** gopls returned the entire enclosing function. Replaying
  the same seven-line selection on the seeded Gin file reduced the preview
  from 848 to 199 tokens by omitting unchanged lines between the replacement
  and helper insertion. This measures a response in isolation.

### Voluntary caller lookup

The [navigation key](../benchmarks/navigation.csv) covers eight names each
in Django, TypeScript and Go. One assignment per project used the same
questions for each build. The optional v0.3.0 arm differs from the earlier
experiment that required agents to start with a semantic lookup.

| Optional setup | Assignments invoking tools | Correct rows | Command and result tokens |
| --- | ---: | ---: | ---: |
| v0.3.0 | 1/3 | 24/24 | 4,213 |
| Batch lookup prototype | 3/3 | 24/24 | 4,535 |
| Added scan coverage and guidance | 1/3 | 24/24 | 4,453 |
| Revised catalog and guidance | 2/3 | 24/24 | 4,597 |

In the last run, Django used 1,482 tokens, TypeScript 1,842 and Go 1,273.
The Go agent chose only shell commands. Both agents that used batches
also ran broad searches. Adoption varied across trials and none beat
the earlier 3,767-token shell total. Different builds and agents ran
once per assignment. There is no demonstrated gain in voluntary adoption.

Uncorrected semantic counts matched 22/24 rows. The new source check
flagged the missed Django `_json_script` alias and a Go callback passed
as a value (`validCookiePathByte`). It also surfaced two Django docstring
examples. These hints help prioritize review. Automatically adding every
candidate would introduce errors.

### Compact locations for an interface

We compared full and compact replies from the same warm gopls session on
[Go's `http.Handler.ServeHTTP`](mcp.md#compact-implementation-and-reference-locations).
Both are existing tools that agents can load on demand.

| Tool | Distinct locations | Files | Full → compact tokens |
| --- | ---: | ---: | ---: |
| `implementations` | 28 | 20 | 1,371 → 224 |
| `references` | 80 | 26 | 4,007 → 405 |

We independently grouped the raw locations by relative path and one-based
line and checked exact equality against compact output. All nine concrete
`ServeHTTP` methods in `net/http/server.go` appeared in the implementation
list. This measures serialization of one target. Absolute URI lengths affect
the full counts. The language server still performs the same query.

## Godot C++ engine audit

We tested [Godot at 1c0ed85](https://github.com/godotengine/godot/tree/1c0ed854a9a9ecf52891d1bba3b2f1eea2eea886)
on Linux with clangd 22.1.1. The checkout had about 4.59 million lines in
C/C++ source and header files including dependencies, 1.67 million outside
`thirdparty`, and 3,126 compilation commands. We built selected translation
units. This was a Godot test. Unreal Engine source was unavailable.

### What the agents did

Fresh Astra 6.3 agents used the [same limits and tokenizer](#how-the-agents-were-tested)
as the earlier trials. Both workflows got **all the requested locations,
classifications and behavior answers right**. The optional agents all used
structured-tools. The run with final instructions used less text on the
first task and more on the second. Across this pair, command and result tokens
increased from 7,114 to 8,682 (+22.0%).

| Assignment | Shell | Optional tools, first instructions | Revised instructions | Final instructions |
| --- | ---: | ---: | ---: | ---: |
| Five AABB methods, bindings and tie breaking | 3,279 | 5,193 | 3,354 | 3,025 (−7.7%) |
| Three names shared by several types and plane tangency | 3,835 | 4,721 | 4,553 | 5,657 (+47.5%) |

The final five-method run searched once and read four methods. The second
agent requested a caller batch, searched all three names and then ran a
script to check receiver types. Total time in commands rose from 1.36 to
9.48 seconds and from 3.15 to 7.96 seconds, respectively. Times include
wrapper commands on a shared host and exclude agent thinking and server
startup.

Each cell is one run. Counts include commands and output emitted by the
wrapper, including retries. Slow commands could finish after the client
returned a session ID. The revised and final runs allowed a 30-second
client wait. Those prompts discouraged duplicate searches. With the
revised prompt one agent retried after passing `verify` to `read_symbol`,
which does not accept it. The final instructions retain the advice on
duplicate searches and omit that flag. These runs cannot isolate the effect
of wording. They exclude model reasoning, prompts, tool definitions and
final answers.

- **Five methods.** Count distinct direct call lines and files per method
  in tracked `.cpp` and `.h` files including tests. Locate Variant bindings
  separately. `get_longest_axis_index` has 13 lines in 11 files.
  `get_shortest_axis_index`, `get_longest_axis` and `get_shortest_axis`
  each have one. `find_intersects_ray` has eight in three files. The four
  axis methods have registrations at `core/variant/variant_call.cpp` lines
  2536–2537 and 2539–2540. Line 2544 binds a ray wrapper. Equal positive
  dimensions select X. Inclusive comparisons select Z.
- **Shared names.** Count production calls on concrete AABB receivers.
  `intersects_segment` has four, `intersects_plane` and `get_volume` one
  each. List `core/math/bvh_abb.h:205` separately because the template
  parameter defaults to AABB. For the unit cube touching a plane through
  the origin, +X returns true and −X false. Replacing `> 0` with `>= 0`
  reverses both results.

For the first assignment, an earlier optional run during indexing with
[2fa56af](https://github.com/marknefedov/structured-tools/commit/2fa56afe13adaf71dc83e93e95a7b5af4b846937)
used 3,800 tokens. A short-name lookup failed. With background indexing
disabled, forcing the initial batch cost 3,317 on that build, 3,861 with
short-name support and 5,231 with the scan-gap hint. All recovered using
shell search. The 5,193 and 5,231 runs repeated a batch. The second
assignment used a warm index. These are exploratory runs on two tasks
with easily searchable names. There is no demonstrated agent accuracy
gain or general repository-size threshold here.

### Repeated comparison on two more Godot reviews

**The compact result became more accurate. The agent still tied shell
on correctness and spent more tokens in aggregate.** We ran two fresh
pairs of Astra 6.3 agents per task with the same wrapper, tokenizer and
limits above. Each agent with access to the revised tools chose to use
`incoming_calls`. It also ran a shell search. The revised guidance
suggested starting with a batch for shared names and checking uncertain
sites and gaps. Both arms got every required call site and behavior
answer right in all four comparisons.

| Command and result tokens | Shell, first | Optional, first | Shell, repeat | Optional, repeat |
| --- | ---: | ---: | ---: | ---: |
| Plane intersections under `modules/` | 3,002 | 3,236 | 2,954 | 3,276 |
| Basis transforms under `scene/3d/` | 3,803 | 3,241 | 3,133 | 4,358 |
| Total | 6,805 | 6,477 (−4.8%) | 6,087 | 7,634 (+25.4%) |

The total rose from 12,892 to 14,111 (+9.5%). Time inside commands rose
from 1.84 to 5.83 seconds with a warm index on a shared machine. These
are two distinct questions. Repeated runs capture some variation in how
the agent searches. They cannot establish an effect across repositories,
models or tasks. In particular, perfect shell scores leave no room to
demonstrate a gain in final-answer accuracy.

The [probe](../benchmarks/godot.py) includes the reviewed answer keys.
Count concrete direct calls in tracked `.cpp` and `.h` files, including
editor code. Exclude declarations, definitions, comments, strings and
same-named methods on other types.

- `Plane` has four `intersects_ray` calls, three `intersects_segment`
  calls and no `intersect_3` calls in scope. Only `intersect_3` guards
  the output write. Ray and segment allow a small negative parameter
  through `-CMP_EPSILON` and do not clamp the result.
- `Basis` has eight `inverse` calls on six lines, four `orthonormalized`
  calls and seven `transposed` calls. All three operate on copies.
  Transposing `diag(2,3,4)` leaves it unchanged. Inversion produces
  `diag(1/2,1/3,1/4)`.

To check the Basis counts independently, we added a distinct deprecation
message to the three declarations in a disposable copy of
`core/math/basis.h`. GCC 14.2 compiled 21 candidate translation units
with `-fsyntax-only -Wdeprecated-declarations` and their build flags.
We counted only diagnostics for those methods under `scene/3d/`.
GCC identified two separate columns on each of lines 109 and 146 in
`retarget_modifier_3d.cpp`. The previous compact result represented
17 of 19 positions. With [multiple](mcp.md#batch-callers) it represented
19/19. In a warm replay without the optional disk scan, this added 24
response tokens (203 to 227) and no additional LSP request. The Plane
response stayed at 130. With background indexing disabled, the first
batch returned zero in-scope positions on both tasks.

#### Other experiments on the same questions

Each entry below is a single exploratory run. These alternatives were
part of development and share the same two questions.

| Approach | Plane | Basis | What the agent did |
| --- | ---: | ---: | --- |
| Earlier optional tools | 3,828 | 5,457 | Used tools only on Basis |
| Prototype bundling source and caller snippets | 5,049 | 5,404 | Also searched both trees. We dropped the prototype |
| Guidance suggesting `verify:false` for indexed builds | 2,676 | 3,246 | Both agents chose shell only |
| Required first batch with `verify:false` and the warm index | 2,843 | 3,382 | Both agents also checked source |

A required warm batch without the new position counts used 3,210 on
Basis. All these agents answered correctly. Skipping verification saved
text in the forced pair compared with the first shell runs. It can hide
omissions during indexing, so verification remains on by default.

### What clangd found

The [Godot probe](../benchmarks/godot.py) grades the complete sets of
method, path and line triples, position counts, rename spans and replacement
text including duplicates. Hints receive separate scores. The earlier
[nine checks](#language-server-checks) are useful smoke tests. In a
synthetic negative control all nine passed despite a missing caller, an
extra caller and incorrect rename columns. The [new grader tests](../benchmarks/test_godot.py)
require those errors to fail.

During a fresh background index, successive queries on the earlier build
found **3, 18, 22 and 24** of the 24 direct calls. The last two also
returned four macro registrations. The rename preview grew from 10/16 to
14/16 to 16/16. A single empty result early in startup hid 13 callers of
`get_longest_axis_index`. Repeating a query cannot certify completeness.

| Probe | Background disabled, first pass | Warm disk index | What the revised source check flagged |
| --- | --- | --- | --- |
| Five qualified names in `aabb.cpp` | 1/24 | 24/24 plus 4 | All 23 cold omissions and all 4 warm registrations |
| Same five short names | 1/24 | 24/24 plus 4 | Same coverage. Previously all five lookups failed |
| Same five via `aabb.h` | 2/24 | 24/24 plus 4 | All 22 cold omissions, previously 13 plus 11 unrelated hints |
| `intersects_segment` in `modules/godot_physics_3d` | 0/2 | 2/2 | Cold suggestions include both calls plus a Plane and a Face3 call |
| Rename `get_longest_axis_index` | 2/16 | 16/16 | All 14 cold omissions plus a diagnostic string |
| Three shared names, excluding tests | 1/6 | 6/6 plus 3 | Two warm registrations flagged. The template call still needs review |

A registration counts for this native rename and is excluded from direct
calls. The first qualified response grew from 351 to 3,060 bytes with
the 23 candidate lines. The bounded scan covered 7,209 files in that run
and reported `search_within` for `thirdparty`. On the shared names it
also suggested 20 other lines with a warm index. Check receiver types
before acting on suggestions. `verify:false` on `incoming_calls` can
avoid duplicate work if you already have an independent source check.

### Repeating the engine checks

Use a disposable, trusted checkout with the Linux editor build dependencies,
SCons, clangd, Python 3.10+ and a release build of structured-tools on `PATH`.
Run the following from the structured-tools repository.

```sh
git clone https://github.com/godotengine/godot.git /tmp/godot-probe
(
  cd /tmp/godot-probe || exit 1
  git checkout --detach 1c0ed854a9a9ecf52891d1bba3b2f1eea2eea886
  scons platform=linuxbsd target=editor tests=yes compiledb=yes compiledb_gen_only=yes
  scons platform=linuxbsd target=editor tests=yes core/object/gdvirtual.gen.h \
    modules/modules_enabled.gen.h core/extension/ext_wrappers.gen.h \
    core/extension/gdextension_interface.gen.h core/version_generated.gen.h \
    core/disabled_classes.gen.h core/license.gen.h core/authors.gen.h \
    core/donors.gen.h tests/force_link.gen.h
)
python3 -m unittest discover -s benchmarks
python3 benchmarks/godot.py /tmp/godot-probe --no-background --passes 2
python3 benchmarks/godot.py /tmp/godot-probe --warmup 1200
python3 benchmarks/godot.py /tmp/godot-probe --warmup 25 --passes 2
```

The probe prints JSON lines. `--no-background` deliberately limits the
index. The other commands start clangd with four workers and allow time
to populate and reload its cache. A fixed delay cannot guarantee readiness.
The measured warm run reused disk shards after about 20 minutes of indexing.
Build flags, generated headers and machine load affect the results.

### Compiler and behavior checks

In a disposable copy we added a required integer to the declaration at
`core/math/aabb.h:97`. Feedback reported one checked file with no new
errors. GCC 14.2 rejected two previously passing translation units,
`core/math/quick_hull.cpp` and `tests/core/math/test_aabb.cpp`, using
`-fsyntax-only` with their compilation database flags. Explicit diagnostics
on the dependent source also caught the failure. The revised tool returned
`check_callers:true` on the header edit. It advises a build and does
not run one.

We also linked `aabb.cpp` to small C++ programs using
`-ffunction-sections -fdata-sections -Wl,--gc-sections`. Changing both
strict comparisons in `get_longest_axis_index` made the equal-size case
return 2 instead of 0. Changing the plane comparison reversed both tangent
cases. Both variants compiled. The first edit reported `unchecked:1`.
We restored the original sources. No full engine build or test suite ran.

## Context and resource checks

For each of the five symbols per [pinned project](#language-server-checks),
we compared four independent calls (`read_symbol`, full `incoming_calls`
without verification, `outgoing_calls` and `diagnostics`) with one
`read_symbol(context=true)`. The read shares hierarchy preparation, limits
the number of relationships and drops raw protocol metadata. The probe
checks source, declaration line, one known caller line, and availability
of callee and diagnostics lists. It cannot verify every edge or diagnostic.

| Project | Four replies, bytes | Context reply, bytes | Known caller found, separate → context |
| --- | ---: | ---: | ---: |
| Bevy | 82,262 | 6,520 | 5/5 → 5/5 |
| rust-analyzer | 38,214 | 9,411 | 5/5 → 5/5 |
| TypeScript | 19,587 | 3,903 | 5/5 → 5/5 |
| Go | 18,952 | 4,645 | 5/5 → 5/5 |
| Gin | 14,888 | 2,787 | 5/5 → 5/5 |
| fmt | 13,245 | 3,521 | 5/5 → 5/5 |
| Django | 14,840 | 4,731 | 2/5 → 2/5 |
| **Total** | **201,988** | **35,518** | **32/35 → 32/35** |

Both passes gave the same totals. This is **82.4% fewer MCP text bytes**
for a bounded overview. It omits detail and may truncate the list of
callers. The independent calls ran first, so their cache state differs.
These figures do not measure total agent tokens or speed.

All 35 source and declaration checks passed. Both approaches missed
Pyright callers of `escapejs`, `avoid_wrapping` and
`strip_spaces_between_tags`. Pyright returned no outgoing hierarchy for
`avoid_wrapping`. A separate earlier trial hit the context timeout on
`_strip_once`. On Bevy, prioritizing same-file edges restored a known
`get_sub_app_mut` caller that previously fell outside the 12-item cap.

### Batch CPU, memory and elapsed time

We used optimized Linux builds on the same host, with one warmup followed
by five repetitions per project and build. Each row gives the medians for
v0.3.0 → batch. Each repetition looked up the same eight names used above.
The baseline requested each by name. Batches grouped names by defining
file, scoped callers to the specified directory, requested summaries and
kept the disk check enabled. Go also excluded test files. The recursive
Go filter can include subpackages, so check the scope for top-level-only
questions. The results differ in detail and include review hints.

| Project | Requests | Argument + result tokens | Wall seconds | CPU seconds | Resident MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| TypeScript compiler | 8 → 1 | 330 → 227 | 0.117 → 0.066 | 0.19 → 0.10 | 749 → 760 |
| Go net/http | 8 → 4 | 255 → 341 | 1.832 → 0.938 | 2.05 → 1.03 | 471 → 429 |
| Django | 8 → 1 | 337 → 255 | 4.825 → 4.830 | 4.84 → 4.91 | 1,417 → 1,386 |

These are direct MCP replays. Token counts cover compact JSON arguments
and returned text blocks, excluding fixed routing fields, protocol framing
and subsequent agent verification. CPU is the change in user and system
time from Linux `/proc` for the MCP process, broker, server and workers
present after warmup. Memory sums their resident sets at the end of each
repetition. It can double-count shared pages and miss short-lived workers
or peak usage. Timings exclude startup and vary with caching and host load.
The Python server dominated this workload. The four Go groups repeated
scope fields and added a callback warning, increasing text despite lower CPU.

### Real extraction and bug checks

With the binary and servers on `PATH`, run the following in a trusted
environment. The extraction probe creates temporary modules and makes
no edits to your checkout.

```sh
python3 benchmarks/ide.py go
python3 benchmarks/ide.py rust
python3 benchmarks/probe.py bevy /path/to/bevy --context --passes 2
```

With gopls and rust-analyzer, the script found the caller, verified that
preview left the file unchanged, rejected an ID after a concurrent edit,
reconstructed the applied result from the preview, checked for new
diagnostics in the response and passed five pricing cases before and after
extraction. The Go probe also introduced an invalid
string return, observed the type error in context and verified it cleared
after repair. The Go probe checks deletion guards for `init` and an
implicitly invoked `String` method, permits an
unused method preview and checks that changing a signature prompts caller
review. It verifies the resulting failure in the test file using `go test`
and then restores the signature. A separate TypeScript probe returned a
command-only action, which the tool refused. This sample establishes
support for these specific selections. More complex control flow can yield different actions.

### Automatic edit feedback

Run `python3 benchmarks/feedback.py all --callers --passes 2`. For
each number of dependent files, the probe alternates feedback off and
on while adding and removing a required parameter. It checks the edited
file and all sampled callers, requires clean repairs and verifies that a
third caller is reported as unchecked. All 120 edits passed on the
optimized build. The table shows warm median milliseconds per edit,
including repairs.

| Server | 1 caller off / on | 2 callers off / on | 3 callers off / on |
| --- | ---: | ---: | ---: |
| gopls | 2.6 / 8.4 | 2.2 / 9.2 | 1.8 / 9.2 |
| rust-analyzer | 5.8 / 10.4 | 1.9 / 5.8 | 5.4 / 7.2 |
| Pyright | 1.4 / 274.7 | 1.6 / 272.8 | 2.0 / 277.6 |
| typescript-language-server | 5.7 / 957.6 | 11.3 / 920.2 | 6.8 / 986.8 |
| clangd | 8.0 / 31.8 | 15.8 / 64.4 | 9.1 / 42.4 |

The C++ fixture uses C linkage for stable symbol identity. With C++
linkage, clangd could lose track of the unsampled third caller after
a signature change. The earlier sequential TypeScript checks could
lose a complete caller sample on timeout. Separate scripted editor
tests cover a stale cached report, missing or delayed changes, URI
aliases and a slow baseline. A late server message without version
information can still be ambiguous. The [bounded sample](mcp.md#automatic-edit-feedback)
cannot establish that all callers are correct.

#### Errors inside an edited file

Run `python3 benchmarks/feedback.py all --passes 4` with the optimized
binary and servers on `PATH`, or replace `all` with `go`, `rust`, `python`,
`typescript` or `cpp`. Set `STRUCTURED_TOOLS` to select a binary. This uses
temporary projects and `replace_symbol_body`. After warming the server, each
cycle introduces a string return in a numeric function, changes whitespace
while retaining the error, then repairs the function. The script alternates
which mode runs first and verifies each write.

| Language server | Median ms per edit, feedback off | Median ms per edit, feedback on |
| --- | ---: | ---: |
| gopls 0.25.0 | 1.6 | 4.9 |
| rust-analyzer 1.100.1 | 4.1 | 6.3 |
| Pyright 1.1.414 | 1.8 | 274.6 |
| typescript-language-server 5.1.3 | 5.4 | 910.5 |
| clangd 22.1.1 | 9.6 | 29.9 |

Each median covers 12 writes on one machine, including the MCP round trip.
With feedback enabled, all 20 introductions reported an error. The 20
whitespace changes and 20 repairs reported no new findings. These repeat
one example per language. Push diagnostics can take hundreds of milliseconds
to arrive. Use `"feedback":false` for intermediate writes when latency matters.

Later repeats on a shared host exposed incomplete checks. On a
whitespace-only change, Pyright returned the current type error without
a baseline. In a separate run rust-analyzer returned `unchecked:1`
on the first seeded error. Both failed the probe's requirement for a
complete comparison. An `unchecked` response still requires validation
even if `new` is absent.

In a separate check, we edited one function per disposable checkout at
the [revisions below](#language-server-checks). We omitted the TypeScript
test tree and disabled rust-analyzer's check on save. Each edit reported the
seeded problem. Each repair restored the original bytes with no new findings.

| Project | Function | Seeded problem |
| --- | --- | --- |
| rust-analyzer | `skip_whitespace_token` | Returned a Boolean in place of an optional token |
| Gin | `filterFlags` | Returned an integer in place of a string |
| TypeScript | `isRootedDiskPath` | Returned a string in place of a Boolean |
| Django | `_strip_once` | Returned an undefined name |
| fmt | `is_integral_type` | Returned an undeclared identifier |

A separate Rust fixture shows why builds still matter. The server reported
a syntax error and a type mismatch, but both automatic and explicit
diagnostics missed an undefined call to `broken(x)` that `rustc` rejected
with E0425.

A compact, one-file disk rename without a separate review used 15 tokens
with feedback off and 21 with `"feedback":{"checked":1}` in compact JSON
(`o200k_base`). These are response sizes. The checks measure detection
and latency without an agent and cannot establish net LLM token savings
or a change in task success.

A separate Go probe moved `undefined: absent` from one function to
another in the same file. The before and after reports had the same
message and count, so feedback showed no new error. Ignoring line shifts
avoids repeating unchanged warnings but can hide a replacement error.
Go interface dispatch and callbacks can also have no references by name.
The deletion guards cover the examples above. Reflection, indirect
calls and unindexed implementations remain risks.

## Language server checks

The [Python probe](../benchmarks/probe.py) checks five functions per
checkout against known declaration and use lines. The first run passed
**308 of 315 checks** on Linux x86-64. These are targeted checks. A pass
can still miss other references, callers or edits.

| Project and revision | Server | First pass | Misses |
| --- | --- | ---: | --- |
| [Bevy](https://github.com/bevyengine/bevy/tree/477989b499decacf02fc2ad42d44ac87582ff893) | rust-analyzer 1.100.1 | 45/45 | None |
| [rust-analyzer](https://github.com/rust-lang/rust-analyzer/tree/ff273878e4617eb21b16406673b1fa4faa5b6632) | rust-analyzer 1.100.1 | 45/45 | None |
| [Django](https://github.com/django/django/tree/56b3b1bf02099ec86c6a4ef7ed17dd674689cedd) | Pyright 1.1.414 | 41/45 | `avoid_wrapping` references, enclosing symbols, callers and rename preview |
| [TypeScript 5.9.3](https://github.com/microsoft/TypeScript/tree/c63de15a992d37f0d6cec03ac7631872838602cb) | typescript-language-server 5.1.3 | 42/45 | `isRootedDiskPath` definition, references and enclosing symbols |
| [Go 1.27.5](https://github.com/golang/go/tree/go1.27.5/src/net/http) | gopls 0.25.0 | 45/45 | None |
| [Gin](https://github.com/gin-gonic/gin/tree/c46982bef4e631cd6e8af239a581325625c73dcc) | gopls 0.25.0 | 45/45 | None |
| [fmt](https://github.com/fmtlib/fmt/tree/0da31ba0160b5fc08a0bccb850a33e2542f4b46e) | clangd 22.1.1 | 45/45 | None |

The probe waits for one nonempty reference list before scoring, then
runs without retrying scored calls. `definition` must find the declaration
from a use. `references` and `rename_preview` must include both locations
and the preview must use the requested name. `referencing_symbols` and
`incoming_calls` must include the selected use. `find_symbol` checks the
name and range, `read_symbol` checks source against disk, `hover` checks
the name and `document_highlights` checks the declaration.

### Does repeating the query help?

In separate two-pass sessions, some initial misses disappeared. Simply
receiving a reference list does not mean that the whole index is ready.

| Project and server | Pass 1 | Pass 2 | Remaining misses |
| --- | ---: | ---: | --- |
| TypeScript, typescript-language-server | 42/45 | 45/45 | None |
| Django, Pyright | 41/45 | 45/45 | None |
| Django, Pyrefly 1.5.3 | 33/45 | 45/45 | None |
| Django, BasedPyright 1.40.2 | 42/45 | 42/45 | Three rename previews |
| Django, ty 1.4.0 | 43/45 | 43/45 | Two hover responses lacked the name |

### Structural edits

A separate `--structural` run tests the same 35 targets with `dry_run`.
For `insert_before_symbol`, `insert_after_symbol` and `replace_symbol_body`
it checks the destination, exact range and replacement against the symbol
outline and source on disk. This checks consistency with the server's
outline. It does not evaluate whether generated code would compile.
`safe_delete_symbol` must refuse every target because each has a known use.

Before the extra deletion check, the broker would have allowed four
deletions on both passes. Pyright missed outside references to `escapejs`,
`avoid_wrapping` and `strip_spaces_between_tags` in Django. The TypeScript
server missed `isDiskPathRoot`. No files were deleted.

After the fix **140/140 checks passed on each of two passes**. On the
first, language server references blocked 33 deletions. The source scan
blocked `escapejs` and `isDiskPathRoot`. On the second, references blocked
all 35. Timing can change which check catches a use. A mere timeout or
server error does not count as a successful refusal. The scan can also
block legitimate deletions because of homonyms or incomplete coverage.

### Running the probe

Build with `cargo build --locked` and put the selected language server
on `PATH`. Use an isolated, trusted checkout without an attached editor.
The script uses the Python standard library and prints one JSON record
per check, including elapsed milliseconds and response bytes on success.
Only the primary MCP block can satisfy a check. Review hints do not count
as correct locations.

```sh
export STRUCTURED_TOOLS="$PWD/target/debug/structured-tools"
python3 benchmarks/probe.py typescript /path/to/TypeScript --passes 2
python3 benchmarks/probe.py django /path/to/django --server pyrefly --passes 2
python3 benchmarks/probe.py bevy /path/to/bevy --structural
```

Use `--help` for the project names. For the Rust runs we set `checkOnSave`
to `false` and `numThreads` to `4` with default Cargo features. For fmt
we put `-std=c++17`, `-Iinclude` and `-xc++` on separate lines in a root
`compile_flags.txt`. For Go we used a disposable Go toolchain copy,
set `GOROOT` to it and passed its `src` as the root, copying `_go.mod` to
`go.mod` there. Go dependencies were offline. Server versions, caches,
dependencies and scheduling can change the results.

### Small cross-language fixtures

In a separate check on tiny projects with two calling files, a homonym
and a string literal, all ten servers passed coordinate-based references,
definition and caller context after warming up. Seven returned a diagnostic
for a deliberately undefined name. rust-analyzer, pylsp and Jedi returned
none in this run. Eight produced an exact applied rename. Jedi's edit was
blocked for an unverified version. BasedPyright changed the declaration
alone. pylsp resolved references by position but missed the name lookup.
See [call hierarchy support](#tool-selection-and-server-support) below.

## Finding call sites in Bevy and rust-analyzer

The following fixed-evidence experiments used the earlier Rust build.
They isolate how much text agents have to read without interactive searches.

Use [compact incoming calls](mcp.md#call-lines-by-file) for questions about
**where** a function is called. Keep the full response for caller names and
precise ranges. Use `referencing_symbols` for uses beyond calls.

## What changed the answers?

We tested 16 targets in each repository. For each target, Astra 6.3 had to
count distinct call-site lines across the repository, count the files
containing those calls and list the exact lines in a specified file. All
three answers had to match. The [earlier reading test](../README.md#astra-63-code-navigation)
asked only the first two questions for half of these targets.

| Evidence | Default Cargo features | With four Bevy features | Evidence tokens with four features |
| --- | ---: | ---: | ---: |
| Compact references | 28/32 | 32/32 | 8,082 |
| Call lines grouped by file | 28/32 | 32/32 | 4,106 |
| Grouped lines plus totals (experiment) | 28/32 | 32/32 | 4,491 |

Grouping reduced reading volume. Adding totals cost another 385 tokens
without changing any answer. The accuracy gain came from indexing the
right code. The default configuration missed seven lines across four
methods. [These Cargo features](configuration.md#cargo-features) restored them.

| Bevy module | Affected methods on `App` | Missing lines |
| --- | --- | ---: |
| [CI testing](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_dev_tools/src/ci_testing/mod.rs) | `is_plugin_added` | 2 |
| [Meshlets](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_pbr/src/meshlet/mod.rs) | `get_sub_app_mut` | 1 |
| [DLSS](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_anti_alias/src/dlss/mod.rs) | `sub_app_mut`, `sub_app` | 4 |

The features were chosen after inspecting the misses. This is a targeted
retest. Agents did not discover the configuration on their own.

## Tool output

With the four features enabled, the compact call results matched the source
key for all 323 distinct target, file and line combinations. The full
hierarchy includes caller details. Reference lists can also include imports.

| Successful MCP text payloads | Bevy | rust-analyzer | Total tokens |
| --- | ---: | ---: | ---: |
| Full `incoming_calls` | 28,031 | 14,253 | 42,284 |
| Compact `referencing_symbols` | 4,730 | 2,810 | 7,540 |
| Compact `incoming_calls` | 2,456 | 1,108 | 3,564 |

These counts exclude question labels. The evidence table includes them.
Full results include absolute paths, so checkout locations affect the totals.
We used tiktoken's `o200k_base` on Linux x86-64 with rust-analyzer 1.100.1.
Neither table measures total model usage, cost, latency or editing success.

## Tool selection and server support

On the earlier build, shorter argument descriptions reduced the serialized 24-tool
catalog from 5,504 to 4,674 tokens. In a separate check, two fresh Astra
agents each saw one catalog and proposed MCP invocations for 16 requests.
Both selected the intended tools for all 16. With the new catalog, Astra
chose compact output for both file-and-line requests and full output for
caller names. Clients decide how much of the catalog enters model context.

In v0.3.0 the static catalog took 4,769 tokens. The initial
[agent catalog](mcp.md#on-demand-tools) used 1,522 (68.1% fewer), counting
compact JSON of the `tools` array. We also verified broker and server PID
reuse on Bevy and rust-analyzer after a 0.4-second disconnect with a
six-second grace period. A repeated query took 0.18 and 0.22 seconds,
respectively. First queries with existing build artifacts took 40.63 and
22.86 seconds on this machine.

With `impact`, the full and agent catalogs take 4,690 and 1,573 tokens
including the `tools/list` wrapper, plus 58 and 65 for instructions. Before
promoting `references`, they took 4,604 and 1,435 plus 56 and 63.
The current catalog costs 140 extra tokens at agent startup. It includes
the sample format and exposes references without a loader call.

We also tested a small project per language with two calling files, an
unrelated symbol of the same name and a string containing the name. After
indexing, compact `incoming_calls` returned the two expected lines with
rust-analyzer, gopls, clangd, typescript-language-server, Pyright,
BasedPyright, Pyrefly and ty. On this fixture pylsp and Jedi Language
Server rejected call hierarchy requests. `referencing_symbols` returned
the expected uses on all ten servers after filtering a declaration
echoed by Jedi. This checks one example per server.

## How to repeat the comparison

Check out the revisions linked below. Query each name in its defining file
with the three MCP formats above. Run Bevy first with default Cargo features,
then with the four project-specific features. Restart the server between
configurations and wait for indexing. Count the text of one successful
response per target and format.

- [Bevy App](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_app/src/app.rs)
  — `set_runner`, `plugins_state`, `sub_apps_mut`, `insert_sub_app`,
  `remove_sub_app`, `edit_schedule`, `should_exit`, `is_plugin_added`,
  `get_sub_app`, `get_sub_app_mut`, `sub_app_mut`, `sub_app`,
  `get_added_plugins`, `add_boxed_plugin`, `init_schedule`, `set_error_handler`.
- [rust-analyzer syntax](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/syntax/src/algo.rs)
  — `ancestors_at_offset`, `skip_whitespace_token`, `least_common_ancestor`,
  `least_common_ancestor_element`, `neighbor`, `previous_non_trivia_token`,
  `next_non_trivia_token`, `non_trivia_sibling`.
- [rust-analyzer IDE helpers](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/ide-db/src/helpers.rs)
  — `pick_best_token`, `pick_token`, `mod_path_to_ast`,
  `mod_path_to_ast_with_factory`, `visit_file_defs`, `lint_eq_or_in_group`,
  `is_editable_crate`, `get_definition`.

We built a separate answer key from whole-word Rust source matches. We
checked call syntax and excluded declarations, comments, imports and unrelated
methods with the same name. Tests, examples and conditional code counted.
For each target we asked about the file with the most call lines, breaking
ties by path, or the defining file for zero calls.

Six fresh agents at medium reasoning each read one 32-question batch with
one format and configuration. No extra searches or scripted counting were
allowed. For these examples, agents reading compact references were told
that entries ending in `-` were imports. In general that marker means only
that no enclosing symbol was found. The grouped batches used a projection
of real call hierarchies. We then verified that the compact MCP output
matched the projection. These selected questions cover one navigation task.
