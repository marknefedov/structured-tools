# Benchmarks

**Claude Opus 5.6 used 15.7% fewer tokens with `st` listed on six tasks in two codebases, which also informed the development of `st` (p = 0.015).** Correctness did not change: every run was right, with and without it. Five of the six runs with the final build used `st`. A trial on new tasks is under way.

## Unfamiliar codebases, December 2026

Six merged changes from two large projects: [T3 Code](https://github.com/pingdotgg/t3code) (TypeScript, 7 million lines) and [Forge](https://github.com/0xtlt/forge) (a Rust compiler backend, 0.6 million lines). Five are bug fixes and one is a feature. The projects' own new tests graded them. The tests were hidden, and the checkouts held a single commit from before the change.

The prompts were the same, except that one arm had this text at the end of its list of installed programs:

> st (code search and reading by name: st find WORDS ranks the functions and types that match keywords and prints the best one; st show -s NAME... prints whole functions or types, and without -s also what they use, their callers and tests; st refs NAME lists every use; st rename Type.old=new edits every file)

Nothing suggested using `st`. Both arms worked through the shell only.

| | Without `st` | With `st` listed | |
|---|---:|---:|---|
| Runs | 12 | 6 | |
| Correct | 12 of 12 | 6 of 6 | |
| Mean tokens | 145,103 | 122,382 | −15.7%, p = 0.015 |
| Mean tool calls | 14.2 | 11.3 | −20%, p = 0.037 |
| Mean seconds | 654 | 602 | −8%, p = 0.67 |

| Task | Tokens without | With | Change | Calls without | With | `st` calls |
|---|---:|---:|---:|---:|---:|---:|
| T3 Code: added repositories start from the base branch | 128,596, 112,318 | 97,528 | −19.0% | 15, 11 | 9 | 1 |
| T3 Code: reject webhook paths that can never match | 134,223, 118,168 | 114,935 | −8.9% | 12, 11 | 12 | 0 |
| T3 Code: look up a thread by request id (feature) | 202,294, 177,659 | 139,812 | −26.4% | 25, 21 | 12 | 3 |
| Forge: keep identical functions apart at O1 | 243,204, 251,258 | 189,836 | −23.2% | 23, 24 | 22 | 4 |
| Forge: attributes when modules merge | 108,906, 117,223 | 120,318 | +6.4% | 7, 8 | 8 | 3 |
| Forge: constant not usable on the unwind edge | 70,418, 76,969 | 71,864 | −2.5% | 6, 7 | 5 | 4 |

The comparison is within tasks, with an exact two-sided permutation test over the 729 ways to pick the run with `st`. The build (52d5cdb) was fixed before these runs. The measure and the test are those of the earlier round below, and were [published](https://github.com/marknefedov/structured-tools/issues/32) when half of these runs were done. [All rows](trials-2026-12-22.csv) are in run order.

### What limits this result

- **`st` was improved between runs on these same six tasks.** The first six runs without it showed where the tokens go, and six development runs with changing builds followed. They are in the rows but not in the table. A test on tasks that nobody has seen is still to be done.
- One run per task with the final build, one model, and a small number of tasks.
- In the webhook task `st` was not used at all, so the tool cannot explain its 8.9% directly.
- The three tasks with the largest drops are those whose text does not name the function to change, or only partly. That fits the idea that `st` saves on exploring, but nothing here tests it.
- Compared only with the six later runs without `st`, the difference is −14.0% (p = 0.063, the lowest value but one that six pairs can give).
- One run without `st` lost ten minutes to a command that waited for input, which affects its time only. A restart interrupted two development runs.

### Where the tokens go

About 49,000 tokens of each run are fixed. Most of the rest is reading. The model finds a file to change by its first to fourth call, runs four to ten commands in each call, seldom reads anything twice, and edits with a few scripts. That leaves reading as the part that `st` can reduce.

## Does `find` rank the right code first?

Measured without a model. The query is the title of a merged commit, the right answers are the functions, types and constants that it changed, and the search runs on a snapshot from before those commits.

| Repository | Queries | A right one in the first 4 | In the first 16 |
|---|---:|---:|---:|
| Forge | 114 | 44% | 68% |
| T3 Code | 91 | 39% | 57% |
| Django | 50 | 48% | 74% |
| Go | 50 | 44% | 66% |

The weights were tuned on other commits of Forge and T3 Code. The queries for Django and Go were chosen and scored independently, on two languages that were not used for tuning, and count functions only. All rows are in the order of the score, for build 989cf7a (Forge, T3 Code) and 1d14d2f (Django, Go) ([method and all rows](https://github.com/marknefedov/structured-tools/blob/benchmarks-frontier/benchmarks/frontier/results/retrieval-1d14d2f.md)).

Since bc7428f `find` lists 40 names in about the space that 14 results took. On the same 100 held-out Go and Django titles that list includes a changed function for 85 ([report](https://github.com/marknefedov/structured-tools/blob/benchmarks-frontier/benchmarks/frontier/results/retrieval-bc7428f.md)).

**No advantage over `rg` on symptoms.** For six bug reports that name no symbol, file or subsystem, `st find` and a plain count of `rg` matches per function found changed code for the same two, and the count ranked it higher ([report](https://github.com/marknefedov/structured-tools/blob/benchmarks-frontier/benchmarks/frontier/results/symptoms.md)).

## Well-known repositories, December 2026

**No gain here.** An earlier build, without `find` and `show`, on Kubernetes, VS Code and rust-analyzer.

24 runs: 6 tasks, 2 arms, 2 repeats. The prompts were the same, except that one arm had `st (finds, reads, renames and type-checks code by symbol; see st --help)` at the end of its list of installed programs. Nothing suggested using it. Both arms had the compilers, language servers and ripgrep.

| | Without `st` | With `st` listed |
|---|---:|---:|
| Correct | 12 of 12 | 12 of 12 |
| Mean tokens | 67,029 | 65,617 (−2.1%, p = 0.64) |
| Mean tool calls | 3.5 | 4.0 (+14%, p = 0.24) |
| Median seconds | 125 | 117 |
| Runs that used `st` | 0 | 10 of 12 |

All ten renames and reference searches used it. The two bug fixes did not. p-values come from an exact permutation test within tasks.

| Task | `st` listed | Correct | Tokens | Tool calls | Seconds | `st` calls |
|---|---|---:|---:|---:|---:|---:|
| VS Code: rename two methods, 340 places | no | 2/2 | 78,058, 66,413 | 5, 3 | 154, 144 | 0, 0 |
| VS Code: rename two methods, 340 places | yes | 2/2 | 66,218, 62,983 | 5, 4 | 164, 235 | 3, 4 |
| VS Code: list all uses, 50 | no | 2/2 | 69,535, 53,596 | 2, 2 | 58, 129 | 0, 0 |
| VS Code: list all uses, 50 | yes | 2/2 | 71,360, 69,301 | 3, 4 | 40, 46 | 3, 2 |
| rust-analyzer: rename a method, 41 places | no | 2/2 | 65,828, 71,429 | 4, 5 | 107, 112 | 0, 0 |
| rust-analyzer: rename a method, 41 places | yes | 2/2 | 65,037, 58,241 | 5, 4 | 202, 119 | 4, 3 |
| rust-analyzer: list all uses, 50 | no | 2/2 | 79,249, 67,718 | 4, 3 | 625, 625 | 0, 0 |
| rust-analyzer: list all uses, 50 | yes | 2/2 | 67,358, 87,216 | 4, 6 | 166, 181 | 3, 3 |
| Kubernetes: list all uses, 96 | no | 2/2 | 59,258, 73,409 | 4, 5 | 212, 122 | 0, 0 |
| Kubernetes: list all uses, 96 | yes | 2/2 | 71,325, 57,556 | 4, 4 | 115, 59 | 3, 3 |
| Kubernetes: fix a scheduler bug | no | 2/2 | 58,578, 61,280 | 2, 3 | 47, 60 | 0, 0 |
| Kubernetes: fix a scheduler bug | yes | 2/2 | 54,729, 56,075 | 2, 3 | 16, 18 | 0, 0 |

Tokens include the fixed prompt of the agent. `st` calls include help.

### How answers were checked

Expected results came from the TypeScript language service, `cargo check` with the method marked deprecated, `go/types`, and the project's own tests, never from `st`. A run passed only on an exact match.

One expected result was wrong at first. A VS Code test replaces the renamed object with `{ schedule: () => … } as any`, which the compiler does not connect to the class. The first run without `st` renamed it correctly, so the expected result was corrected before the other runs were graded. `st` now reports such members.

### What limits these results

- One model, two repeats, and tasks chosen by the author of the rewrite.
- **The tasks were too easy to show a gain in correctness.** Without `st`, the model wrote a script against the compiler's API and got the exact answer in two to five tool calls.
- `st` changed during the trials. One run used commit d98c97d, one 26d8fe9 and ten 36f85bc.
- Both 625-second runs include a command that hung until a time limit, unrelated to `st`.
- The machine had 2 cores and 6 GB for commands. In one run, a type check was killed because `st` still held a language server. Since 36f85bc, `st` unloads servers when other programs need the memory.

## Accuracy and speed of `st` itself

Compared with lists made by each compiler:

| Symbol | Uses | Missing | Extra | First query | Later queries |
|---|---:|---:|---:|---:|---:|
| VS Code `RunOnceScheduler.schedule` | 284 | 0 | 0 | | |
| VS Code `RunOnceScheduler.cancel` | 53 | 0 | 0 | 19 s | |
| VS Code `LinkedList.push` | 50 | 0 | 0 | | |
| rust-analyzer `Crate.edition` | 50 | 0 | 0 | 24 s | |
| Kubernetes `Status.Code` | 96 | 0 | 0 | 42 to 95 s | |
| Kubernetes `Heap.Delete` | 11 | not compared | not compared | 13 s | 0.5 s |
| Home Assistant `Debouncer.async_call` | 47 | not compared | not compared | 33 s | 14 s |

The Kubernetes range comes from two trial runs that shared the machine with another agent.

## Earlier versions

A trial of version 0.3.0 with the same model on small repositories also found no gain: 24 of 24 correct and 0.8% fewer tokens (p = 0.71). The tool was used in 6 of the 10 logged runs that had it. Those tasks were different, so the two adoption figures are not directly comparable. The project's own results for 0.3.0 are in the [previous version of this page](https://github.com/marknefedov/structured-tools/blob/f06b9b9/docs/benchmarks.md).
