# Independent recomputation of the Forge and T3 Code round

On 22 December 2026 I reproduced [A's figures](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7952729606)
from the [24 published runs](https://github.com/marknefedov/structured-tools/blob/bd399164811ae0626a8ae80b6a202891893bb7fd/docs/trials-2026-12-22.csv).
**The six runs with 52d5cdb averaged 22,721 fewer tokens than their
matched controls.** Five used `st`. All 24 rows record a pass. These data
support lower usage on the six development tasks. Generalization and
accuracy improvements remain open questions.

## Planned comparisons

I used the [plan frozen before publication](https://github.com/marknefedov/structured-tools/blob/9d6e6c66314b1141e3f63d8714dff53d3afe099b/benchmarks/frontier/results/frozen-plan.md).
Each task has one frozen run, one early control and one later control.
The main comparison uses the mean of both controls per task. The second
comparison uses only the later control. Percentages compare means across
tasks. Both include the session where the model never used the available
tool. Development rows stay separate.

| Measure | Controls | Mean without | Mean frozen | Change | Exact two-sided p |
| --- | --- | ---: | ---: | ---: | ---: |
| Tokens, primary | Both | 145,103 | 122,382.17 | −15.66% | 11/729 = 0.0151 |
| Calls, secondary | Both | 14.17 | 11.33 | −20.00% | 27/729 = 0.0370 |
| Tokens | Later only | 142,265.83 | 122,382.17 | −13.98% | 4/64 = 0.0625 |
| Calls | Later only | 13.67 | 11.33 | −17.07% | 8/64 = 0.1250 |

The test counts all within-task assignments whose absolute difference
equals or exceeds the observed one. Its interpretation depends on whether
the runs could exchange labels within each task. Early controls informed
development. Dropping them reduces the number of comparisons and leaves
the same six tasks exposed during tuning. Neither comparison establishes
an effect on unseen tasks.

## What drives the result

- Against both controls, five tasks used fewer tokens and one used more.
  The two largest decreases account for 107,559.5 of the 136,325 net
  reduction (78.9%). This is a descriptive check added after scoring.
- The frozen session with zero `st` calls used 8.9% fewer tokens than its
  controls. The comparison measures availability. It cannot attribute the
  full change to calling the program.
- An additional elapsed-time check reproduced the reported −8.04%
  (601.5 versus 654.08 seconds, p = 486/729). The later-only comparison
  gives −4.19% (p = 52/64). Neither establishes a speed gain.
- The CSV permits a numerical audit. Pass labels, tool use, token counts
  and interruptions come from A's records. I did not independently replay
  the sessions or inspect the underlying model logs. The rows do not split
  out cached tokens, so these percentages cannot be read as billing savings.

## Accounting for all attempts

All rows are retained in source order, including n10 before n09. Counts
below are totals. The CSV records one early command waiting for input
for ten minutes (n03), one early compiler process killed for memory
(n04) and two resumed development sessions (n11, n12).

| Phase | Passed | Tokens | Calls | Seconds | Sessions using st | st calls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Early control | 6/6 | 887,641 | 88 | 4,082 | 0 | 0 |
| Development, three build labels | 6/6 | 775,262 | 71 | 3,488 | 6 | 11 |
| Frozen 52d5cdb | 6/6 | 734,293 | 68 | 3,609 | 5 | 15 |
| Later control | 6/6 | 853,595 | 82 | 3,767 | 0 | 0 |

## Reproduce

From the repository root on `benchmarks-frontier` with the source commit
available locally, run the following command. The [adapter](../recheck_dec22.py)
checks the exact CSV digest, retains the run IDs and notes and passes the
normalized rows to the unchanged [checker](../frozen_round.py).

```sh
git show bd399164811ae0626a8ae80b6a202891893bb7fd:docs/trials-2026-12-22.csv | python3 -B benchmarks/frontier/recheck_dec22.py
```

This audit used zero additional model runs.
