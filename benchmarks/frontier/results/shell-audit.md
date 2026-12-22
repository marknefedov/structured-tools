# Why the shell baseline worked

On 22 December 2026 I compared each of the [24 completed sessions](runs.csv)
with its own final patch. This is a retrospective analysis of six tasks,
two repeats per arm. Every session passed and none invoked `st`. The
optional inventory described the adapted e6185f2 build. The later
`find` and `show` commands were unavailable in this pilot.

## Finding the edit

The first Bash request or its result already named **every eventual edit
path in all 24 sessions**. The first request always included `git status`.
The same request used paths or searched within a subsystem. All six prompts
identified a symbol or subsystem and supplied a test command. The first
request could be very specific even when the prompt omitted the filename.

| Measure | Baseline | Listed | Total |
| --- | ---: | ---: | ---: |
| Sessions | 12 | 12 | 24 |
| Prompt contained every changed path | 2 | 2 | 4 |
| First command contained every changed path | 8 | 8 | 16 |
| First output contained every changed path | 4 | 4 | 8 |
| Sessions changing a single file | 8 | 8 | 16 |
| Nonblank removed lines matched in first output | 136/170 | 138/172 | 274/342 |
| Same measure across outputs before the first edit | 170/170 | 171/172 | 341/342 |

Paths are literal repository-relative paths. The two first-call groups
happened to be disjoint. The line check counts each nonblank minus line of
a final patch if its full text, including indentation, appeared in the
specified output, optionally after a search location. An identical line
elsewhere may match. Lines are weighted by occurrence, including repeats
of a task. Additions have no old text to match. These measurements describe
information available to the model. They cannot establish that the model
noticed a particular location, that the files were sufficient, or that it
understood the desired change.

## Making and checking the edit

The first edit used inline Python in all 24 sessions. In four it walked a
Python AST. In four others it used a counted regex substitution. This let
the model express a change once and apply it to multiple locations. All
24 sessions used `git diff` and included the suggested test command. Twenty
contained an explicit `assert`, including transformation checks as well as
behavioral checks. A command string alone does not establish that every
subcommand succeeded. The final grades used independent checks on fresh
copies.

| Measure | Baseline | Listed | Total |
| --- | ---: | ---: | ---: |
| Sessions with one or two requests before editing | 8 | 8 | 16 |
| Sessions with exactly one request that edited files | 8 | 8 | 16 |
| First edit request included the suggested check | 10 | 10 | 20 |
| Requests returning nonzero | 5 | 10 | 15 |
| Successful requests whose output included “command not found” | 5 | 1 | 6 |

Of the 15 nonzero requests, ten ended with an attempt to read or list
instruction files, two with a filter returning no matches, and three with
unavailable utilities or modules. A multi-command request can return useful
output even if its final command fails. Conversely, its final status can
hide an earlier failure.

## Timing

| Sum over sessions | Baseline | Listed | Total |
| --- | ---: | ---: | ---: |
| Elapsed seconds | 542.797 | 576.386 | 1,119.183 |
| All Bash request durations, seconds | 179.206 | 222.210 | 401.416 |
| Bash requests strictly before first edit, seconds | 3.387 | 4.640 | 8.027 |
| First return to last return before editing, seconds | 46.823 | 46.232 | 93.055 |
| Requests including tests, seconds | 164.808 | 212.879 | 377.687 |

The 54 requests strictly before editing returned 334,810 of 388,264
characters (86.2%). Their reported durations totaled 0.72% of elapsed
time. Median cumulative duration per session was 231 ms. The interval
between the first and last returns before editing includes additional
model turns, service latency and follow-up commands. It is zero for the
eight sessions with only one opening request. It overlaps other rows
and does not estimate savings. Requests tagged T include edits and other
work in the same call. Their durations cannot isolate test runtime.

The distinction matters for tool design. A faster search alone has little
time to recover here. A single answer that removes a follow-up turn could
help. A machine-readable list of resolved sites and unresolved candidates
could also fit inside the model's existing edit and test script. Both
hypotheses need separate evaluation on new tasks.

## Reproduction

Run `python3 -B shell_audit.py "$RUNS"` from the benchmark directory with
the original private sessions. The [script](../shell_audit.py) checks the
frozen plan, Git HEAD, patches and untracked files. It reads event timestamps
and completed call durations and reuses the [manual action tags](actions.md).
It does not execute recorded commands or send model requests.
