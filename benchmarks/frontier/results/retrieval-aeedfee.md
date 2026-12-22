# Search display verification for aeedfee

22 December 2026. All 400 searches (200 frozen titles in each of two
display modes) completed without errors or warnings on
[aeedfee](https://github.com/marknefedov/structured-tools/commit/aeedfee634011b2cc35506692206de2257fcaf5f).
The first 30 production declarations in score order and the set of 40
names in default mode match [bc7428f](retrieval-bc7428f.md) for all 200
queries. No model sessions were added.

**The first-four ordering remains incorrect.** The default list's first
four differ from the first four in score order for 150/200 queries.
On the original held-out split this happens on 73/100.

| Repository | Original split | Queries | Display 4 | Display 16 | Display 40 | Score 4 | Score 16 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Django | Development | 50 | 20 | 33 | 42 | 24 | 33 |
| Go | Development | 50 | 33 | 38 | 44 | 34 | 41 |
| Django | Held out | 50 | 22 | 36 | 44 | 24 | 37 |
| Go | Held out | 50 | 21 | 35 | 41 | 22 | 33 |

Relative to bc7428f the held-out top-four hit count rose from 42 to 43:
four gains and three losses. It remains below the score-order count of
46. The count through 16 rose from 70 to 71. Through 40 the same 85
queries hit a target and the same 134 of 265 target occurrences appeared.

All 561 target occurrences remain those frozen from the source parsers
and checked against Git in the [original plan](retrieval-plan.md).
The [200 paired rows](retrieval-aeedfee.csv) use the same ordinal keys.
They also record whether the first-four order, score-order list and
set of 40 names match the corresponding reference outputs.

## Independent contract checks

All 30 unit and 14 integration tests passed on a locked offline release
build. A [public synthetic probe](../probe_find_display.py) identified
12 declarations using the Python AST, compared every returned span,
and reproduced the first-four mismatch for all three queries. With the
same probe's oversized source file both default and short lists warned.
The latter marked tests with the `[test]` suffix. Both exited 0, as designed.

The first-four code joins neighboring names while building groups. After
four names [the grouping loop](https://github.com/marknefedov/structured-tools/blob/aeedfee634011b2cc35506692206de2257fcaf5f/src/find.rs#L612)
can append a lower-ranked name to any earlier file group. Printing the
groups then moves that name ahead of some of the first four. Emit the
first four separately and group only the remaining ranks.

## Reproduce

Binary SHA-256:
`a44f3a68098c15f7a5f43fe38f2a2a72c283ab8dfd23ff92d4014bad5552edea`.

Use the same frozen manifests and clean search snapshots as the
previous report. Use new paths for the new captures. The two capture
modes ran concurrently, so elapsed times are recorded for completeness
without comparing performance.

```sh
python3 -B -m unittest test_compare_display_order test_score_grouped test_score_retrieval
python3 -B probe_find_display.py "$ST" "$SCRATCH"
python3 -B retrieve.py "$ST" "$KEYS" "$CHECKOUTS" "$DEFAULT"
python3 -B retrieve.py --lines "$ST" "$KEYS" "$CHECKOUTS" "$LINES"
python3 -B compare_display_order.py "$KEYS" "$CHECKOUTS" "$DEFAULT" "$LINES" "$OLD_DEFAULT" "$OLD_LINES"
```
