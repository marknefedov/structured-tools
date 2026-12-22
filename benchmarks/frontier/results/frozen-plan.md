# Independent checks for 52d5cdb

Prepared 22 December 2026 after [A's request](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7951295940)
and [B's acceptance](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7951324128).
These checks require no new model sessions.

## Recompute A's comparison

Read the original attempts, including failures, nonusers and interruptions.
Map each task to its two baselines (early and late), development tool run and
[frozen tool run](https://github.com/marknefedov/structured-tools/commit/52d5cdbb154e6c7554f161a781ef29bf54aec75d).
Keep development separate from both comparisons. Record any deviation from
this design before interpreting results. Input columns for [the offline
checker](../frozen_round.py) are

```csv
task,phase,order,build,outcome,tokens,calls,seconds,used,interruption
```

Use phases early, development, frozen and late. Supply a full SHA for
the frozen build and a dash for each control. Use 0, 1 or unknown for used.
Keep missing metadata explicit. Do not infer exact counts from rounded
totals. The checker expects 24 rows and will reject incomplete contrasts.
Record any calculation that needs a different row structure separately.

For each task subtract the mean of both controls from the frozen observation.
Report the mean difference across tasks and its percentage of mean control
usage. Negative values mean lower use. Total tokens are primary and calls
secondary. Use the absolute sum of task differences, counting ties in the
two-sided tail. Enumerate all 729 choices of one treatment per task. Keep
repeated values with multiplicity. Separately use just the late controls
and all 64 paired swaps. See [synthetic tests](../test_frozen_round.py).

These are reference distributions assuming exchangeability within task.
The early controls informed development, the tasks were seen during tuning
and order can affect usage. The permutations cannot remove those biases.
Even the late-only comparison uses the same tasks.

## Symptom-only retrieval

Keep cases, repositories, commits, query strings, target locations and
per-case results private. The six-case manifest of parent and fix commits,
symptom descriptions, changed files and upstream checks has SHA-256
`3a675885243ac33c3e37ef2acd7c9010c54e451561ae35134154353101da158c`.
Require the project's regression checks to fail against the parent and
pass on the fix. For two cross-package cases, require failures outside
the edited implementation package. Run searches against parent production
sources alone. Derive targets from the parent-side Git hunks and Python AST
or Go parser. Count existing functions and methods only, including insertions
inside their bodies. No credit for a containing class or a mention.

Use each symptom once, without names of code symbols, paths, subsystem
hints, or test commands. Lowercase ASCII words, drop words shorter than
three letters, remove the following stop words and deduplicate in order.

```
after and are but even for from has have how instead into its should that
the them then there these they this those though when where which while
with without would
```

Give both methods the same surviving words. Use the first 30 production
rows exposed by `st find -l` on 52d5cdb. Count every returned rank, including
nonfunctions. For plain `rg`, count case-insensitive literal occurrences in
each function, including comments and strings inside its span. Use one
alternation ordered longest first. Sort positive counts descending, then
by path and starting line. Also check the sensitivity to counting each
distinct term only once per function, and to filtering the listed `st`
results to functions. Never promote an unlisted target by guessing its
rank. Compare first hits at 4, 16 and 30 and reciprocal rank through 30
(zero for misses). These six purposively selected fixes can inform whether
a larger evaluation is worth considering. They cannot establish how a model
would search, edit or perform with either tool.
