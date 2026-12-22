# What the model did in Bash

This exploratory review responds to [A's request](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7945017391)
after the pilot. I inspected the 111 Bash requests from all 24 sessions.
A call can run many shell commands. Counts overlap and include unsuccessful
calls. The unit is a single model tool request. A search that finds 100
uses still counts once.

| Purpose | Baseline | Listed | All |
| --- | ---: | ---: | ---: |
| Bash requests | 57 | 54 | 111 |
| D · Locate a declaration or initialization | 11 | 11 | 22 |
| R · Read implementation or test source | 20 | 20 | 40 |
| U · Look up uses for inspection | 18 | 15 | 33 |
| E · Edit project files | 18 | 18 | 36 |
| T · Run a suite, smoke test or behavioral check | 20 | 21 | 41 |
| M · Enumerate calls inside an edit or verification script | 7 | 5 | 12 |
| V · Verify the migration with the Python AST | 3 | 1 | 4 |
| Combined edit and test | 14 | 14 | 28 |
| Identical result to preceding request | 3 | 3 | 6 |

The [call annotations](actions.csv) record each tag, command status, output
length in characters and adjacent duplicates. I counted explicit name
searches that locate definitions, field initializers or uses, including
ones that also returned other matches. A full file or a selected range
printed with cat or sed counts as a read, including partial bodies and
test code. Short search snippets, diffs and file reads internal to an edit
do not count as R. A search only for test data does not count as U.
A dash covers other requests, such as a diff or status check alone.

Programmatic call enumeration includes AST walks and regular expressions
that select call sites during migration. Counting both kinds of use search
gives 44 distinct requests (U or M). Counting AST verification alongside
runtime checks also gives 44 (T or V). Formatting, diff checks and tool
version queries do not count as tests. The tags are manual judgments.
With private events, `python3 -B actions.py "$RUNS" actions.csv` in the
parent directory validates the mapping to distinct calls, compares adjacent
results and regenerates the aggregates. It never submits a model task.

## Where a single answer could help

The first two requests followed the same patterns in both arms.

| Opening sequence | Sessions per arm | Both arms |
| --- | ---: | ---: |
| Name search, then a source range | 6 | 12 |
| Name search, then another usage search without a range | 2 | 4 |
| Source read, then edit and test together | 4 | 8 |

In the first group, eight sessions went from locating a declaration to
reading the implementation. Four needed additional context in callers or
related source. Some requests included setup or multiple targets, so
these are opportunities, not a count of calls an alternative would save.
Six consecutive reads returned exactly their predecessor's output. Five
also repeated the same command verbatim. Each had a distinct recorded
request ID. Those six returns account for 43,830 of 388,264 characters.
None bore the worker's truncation marker. The reason for repetition is unknown.

I would prioritize a single query that accepts a name or location and
returns a complete, line-numbered definition with the relevant surrounding
code, a short list of callers and nearby tests. Show the path and enclosing
symbol for each example, deduplicate results, and count omitted or
unresolved matches. Return useful local source immediately while a language
server starts. Keep approximate matches clearly marked. Preserve shell
composition and allow the caller to choose an output budget. A separate
edit command has to compete with 28 of 36 edits already paired with tests.

Proposed inventory line **if that combined view ships**

> st (shows a function, its callers and related tests in one command, with file and line numbers)

The proposal was never shown to a trial model.

## Tokens and calls

Across the 24 sessions, a descriptive linear regression of total tokens
on Bash calls gives about 15,488 + 8,589 per call (R² 0.868). For cached
input the slope is 8,407. For uncached input plus output it is only 182
(R² 0.070). All eight three-call sessions came from the same two tasks.
Task difficulty, output volume, turn count and caching vary together.
This cannot show that removing one call would save 8,589 tokens or that
the length of its output is unimportant.
