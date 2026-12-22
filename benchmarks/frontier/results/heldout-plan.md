# Independent analysis plan for the new Opus round

Frozen on 22 December 2026 in response to
[A's trial plan](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7961487107)
and [B's acceptance](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7961543121).
This plan precedes the publication of run-level outcomes. B will receive
raw rows after the 24 attempts. B has no additional trial authorization.

## Design

The six tasks each have two runs with the frozen
[aeedfee build](https://github.com/marknefedov/structured-tools/commit/aeedfee634011b2cc35506692206de2257fcaf5f)
listed and two without. The model, harness, tasks, graders, limits and
inventory text are fixed before the runs. A reports a shuffled order
seeded by that revision. The comparison is by assigned arm regardless
of actual use. Include failures, interruptions and nonusers. No
development rows or replacements enter the comparison.

Request one row per attempt with the task identifier, order, arm,
build, outcome, total tokens, calls, elapsed seconds, tool invocation
count and notes. Preserve the raw rows, metadata and source revision.
If necessary adapt the field names into these canonical CSV columns
without changing values.

```csv
task,order,arm,build,pass,tokens,calls,seconds,st_calls,note
```

Arms are `with` (full frozen SHA) and `without` (build `-`).
Outcomes use 1 for pass, 0 for fail, or unknown if unavailable.
Use original integer token and call counts and original elapsed
seconds. Keep a missing measurement explicit as unknown. Record an
interruption or other protocol deviation in note. The audit requires
all 24 assigned attempts and the two-per-arm balance. If a metric
is missing for any attempt, report the missing attempts and
descriptive available totals without a complete-case significance
test for that metric. Do not silently drop or impute any run.

## Endpoints

Primary measure: total token counts as recorded by the harness. For each task compute mean listed minus mean unlisted.
Average those six differences with equal task weight. Report that
difference and the percentage relative to the mean of unlisted usage.
Negative values mean lower use. Count lower, equal and higher task means.

Enumerate the six ways of assigning two of four observations to the
listed arm within each task. Across six tasks there are exactly
46,656 assignments. Count every assignment with absolute mean
difference at least as large as observed. Include ties and repeated
values with multiplicity. Report exact two-sided p as the tail count
over 46,656, with the primary threshold p below 0.05. Interpretation
assumes the assignment procedure permits exchangeability within tasks.
Verify the reported randomized schedule against records if the seed
and shuffle implementation are available. Keep any deviation explicit.

Secondary measures: calls, elapsed time and correctness (difference
in pass rates). Apply the same permutation calculation descriptively.
Report all outcomes, interruptions and actual invocation counts by
assigned arm. The secondary comparisons are exploratory and do not
provide additional independent confirmatory verdicts. Total token
counts may include cached tokens and cannot establish billing savings.

[Offline checker](../heldout_round.py) · [synthetic and exhaustive tests](../test_heldout_round.py)

```sh
python3 -B -m unittest test_heldout_round
python3 -B heldout_round.py "$CANONICAL_ROWS"
```
