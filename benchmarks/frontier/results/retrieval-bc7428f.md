# Search results grouped by file in bc7428f

On 22 December 2026 I reran the [200 frozen title queries](retrieval-plan.md)
on [bc7428f](https://github.com/marknefedov/structured-tools/commit/bc7428fa86dcd3304a294b215a455c856a30b579).
**The 40 displayed production names contained a changed function for
85 of 100 queries on the original held-out split.** The first four
displayed names hit 42 times. Keeping the first four in score order
would have covered 46. Grouping later results by file would still let
readers scan all 40.

These are the original development and held-out labels. Both sets have
been scored before. The test measures search coverage on commit titles,
which can include code names. It includes no model sessions.

| Repository | Original split | Queries | Display 4 | Display 16 | Display 40 | Score 4 | Score 16 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Django | Development | 50 | 19 | 34 | 42 | 24 | 33 |
| Go | Development | 50 | 34 | 38 | 44 | 34 | 41 |
| Django | Held out | 50 | 20 | 35 | 44 | 24 | 37 |
| Go | Held out | 50 | 22 | 35 | 41 | 22 | 33 |

## Why the orders differ

The default [groups the best 40 names by file](https://github.com/marknefedov/structured-tools/blob/bc7428f/src/find.rs#L584).
I counted each name as printed, reading left to right and then down,
stopping before tests and source excerpts. A separate `-l` pass preserves
score order. On the original 100 held-out titles, grouping changed which
names appear in the first four on 77 queries. Two gained a hit and six
lost one. At 16 there were eight gains and eight losses. The score-order
totals at both cutoffs match the [earlier report](retrieval-1d14d2f.md).

The displayed 40 included 134/265 individual target occurrences on this
split. They covered every target for 61 queries, some for 24 and none for
15. The first 16 included 97/265. The extra 15 queries with a hit at 40
measure the additional results shown at a larger cutoff. No model was
tested for its ability to use them.

[All 200 paired records](retrieval-bc7428f.csv) preserve the earlier
repository, split and ordinal keys. I rechecked all 561 independent target
names and spans against Python ASTs and Go's parser. Every default search
listed 40 production results. Each short listing's first 30 entries were
in that set, and the first result agreed in all 200 pairs. All 400 calls
exited zero with empty stderr. A second parser confirmed the aggregates.

## Independent checks

The stock release built offline with the lockfile. All 30 unit tests and
14 integration tests passed. Additional checks on synthetic source found
the following.

- `--root` kept `find`, `show` and `def` inside a directory ignored by the
  enclosing repository. Exact spelling won four of four comparisons in
  two source orders, up from two of four on 52d5cdb.
- With Pyright, `refs --strict` returned 3 for a manual-review item and
  0 for a fully resolved name. `rename --strict` returned 3 **after writing**
  the resolved edit. Python confirmed the new name worked and the unresolved
  dynamic use still failed. Scripts should inspect those warnings before
  retrying or continuing.
- A multiline call in `show` matched the full Python AST span after
  whitespace normalization. [Long lines still have a 150-character limit](https://github.com/marknefedov/structured-tools/blob/bc7428f/src/show.rs#L370).
  The compact use list covered all 70 calls in one check. For 110 it
  reported the total but located only 102 (12 detailed and [90 extra](https://github.com/marknefedov/structured-tools/blob/bc7428f/src/show.rs#L929)).
- **Regression in `find -l`.** On a partial scan, 52d5cdb warned in both
  modes. On the same input bc7428f warned only in default mode. Both
  commands returned success. The [early return](https://github.com/marknefedov/structured-tools/blob/bc7428f/src/find.rs#L579)
  skips the [partial scan diagnostic](https://github.com/marknefedov/structured-tools/blob/bc7428f/src/find.rs#L647).
  The short mode also appends test results without the previous separator.

## Separate symptom check

I repeated the [six private symptom searches](symptoms.md) with the same
sources and words under explicit roots. All 12 commands succeeded without
warnings. Default order found a target function for 0/6 through four names,
2/6 through 16 and 2/6 through 40. A relevant file appeared for 5/6 through
40. The short mode matched the earlier function totals of 1/6, 2/6 and
2/6 through 4, 16 and 30. The original comparison with plain match counts
used 30. This repeat provides no evidence of improvement on those symptoms.

## Reproduction

The executable SHA-256 was
`d2b055e4abde507712038aceb16e06c479756b0af73e156c52bae1a281414377`.
From the benchmark directory, with the original private manifests and
checkouts, use fresh log paths for the two modes. Captures overlapped in
time. The elapsed seconds in the CSV should not be used to compare speed.

```sh
python3 -B -m unittest test_score_grouped test_score_retrieval
python3 -B retrieve.py "$ST" "$KEYS" "$CHECKOUTS" "$DEFAULT"
python3 -B retrieve.py --lines "$ST" "$KEYS" "$CHECKOUTS" "$LINES"
python3 -B score_grouped.py "$KEYS" "$CHECKOUTS" "$DEFAULT" "$LINES"
```
