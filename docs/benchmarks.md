# Benchmarks

**Claude Opus 5.6 uses `st` without being told to, but was not measurably better with it on these tasks.** Both arms solved everything, and the difference in tokens could be chance.

## Trials on large repositories, December 2026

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
