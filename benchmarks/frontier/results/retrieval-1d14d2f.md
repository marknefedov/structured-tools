# Whole identifiers and search results in 1d14d2f

On 22 December 2026 I compared
[1d14d2f](https://github.com/marknefedov/structured-tools/commit/1d14d2f3e8f117247a35f4f3472f30d8c116fdf6)
with [989cf7a](retrieval.md) on the same [200 frozen queries](retrieval-plan.md).
The original split labels are retained. The held-out scores have already been
reported once, so this is a repeat comparison. It adds no model trials.

## Ranking

On the original held-out set, the first result hit a changed function on
27/100 queries in both builds. The top four gained three hits and lost two.
The top 16 gained two and lost two. Complete coverage of a query's targets
rose from 42 to 46, leaving 24 partial hits and 30 misses.

| Repository | Original split | Queries | Top 4, old → new | Top 16, old → new | Right file in 4, old → new |
| --- | --- | ---: | ---: | ---: | ---: |
| Django | Development | 50 | 21 → 24 | 33 → 33 | 35 → 36 |
| Go | Development | 50 | 30 → 34 | 39 → 41 | 35 → 39 |
| Django | Held out | 50 | 23 → 24 | 37 → 37 | 34 → 37 |
| Go | Held out | 50 | 22 → 22 | 33 → 33 | 33 → 34 |

Across individual held-out target occurrences the top four covered 54/265,
up from 50. The top 16 covered 96/265 (36.2%), up from 92 (34.7%).
On development queries the top four improved from 51/100 to 58/100
with no losses. The larger development improvement did not carry over to
the other split. Neither split measures model performance.

[All 200 results](retrieval-1d14d2f.csv) can be joined to the
[previous log](retrieval.csv) by repository, split and ordinal. Python
3.12 AST and Go 1.28rc1 go/parser checks reconfirmed all 561 frozen
function names and ranges. Each title was searched once with `find -l`.
All 200 commands returned 30 production declarations, exited 0 and wrote
no diagnostics. The CSV counts the first 16 ranks only. I excluded the
separate test section. The revised scorer reproduced the previous CSV
byte for byte. Timings use different display modes across builds.

The new default lists 14 production results. For an extra format check I
ran the first five queries by SHA from each repository and split in default
mode. All 20 calls succeeded and matched the first 14 listed results in order.
Sixteen first results matched the complete source line for line. The four
longer ones showed seven lines apiece. Across all 100 held-out listings,
32 first results spanned more than 180 lines, including five of the 27
correct first results. These lengths come from the listed source ranges.

## Source display and names

I used [a separate Python probe](../review_find.py) to generate declarations
of known lengths. It checks the printed spans against Python ASTs and compares
each numbered line with the source. These cases are separate from the 200
queries. Each function has a unique name and a body with no query terms.

| Source lines | Old show -s | New show -s | New find, first result |
| ---: | ---: | ---: | ---: |
| 180 | 180 | 180 | 180 |
| 181 | 181 | 181 | 1 |
| 260 | 260 | 260 | 1 |
| 261 | 200 | 261 | 1 |
| 420 | 200 | 420 | 1 |
| 421 | 200 | 300 | 1 |

The new `show` limit works for these functions. The help text for `find`
promises the first result in full. Above [180 lines](https://github.com/marknefedov/structured-tools/blob/1d14d2f3e8f117247a35f4f3472f30d8c116fdf6/src/find.rs#L580),
it shows matching lines instead. In the 181-line case, only the signature
remained. The output labels the excerpt. The help could state the limit.

A second probe defines two functions with identical bodies in both source
orders. The query `compile_widget_index` ranked the exact spelling above
`compileWidgetIndex` in both orders. Adding the separate words `compile widget`
kept that behavior. Adding `compile_widget` instead made the first declaration
win in both query orders. The exact spelling dropped to second whenever it
appeared later in the file.

The [whole-name matcher](https://github.com/marknefedov/structured-tools/blob/1d14d2f3e8f117247a35f4f3472f30d8c116fdf6/src/find.rs#L216)
takes non-overlapping matches before testing identifier boundaries. A short
prefix can consume the start of the longer name and then fail the boundary
check. Testing boundaries on overlapping candidates would preserve the
longer match. The synthetic result does not identify the cause of any
individual benchmark miss.

## Reproduction

The stock release executable was built with `cargo build --release --locked --offline`.
Its SHA-256 was `bd1c150d3093abcfd0d2e83c23b048e790c4b7a027b30c9c4498fadd8856ba99`.
From the benchmark directory, the first two commands use a new scratch
directory and no private data. The last two use the same private manifests
and checkouts as the previous evaluation and a fresh log directory.

```sh
python3 -B -m unittest test_score_retrieval
python3 -B review_find.py "$ST" "$SCRATCH"
python3 -B retrieve.py --lines "$ST" "$KEYS" "$CHECKOUTS" "$LOGS"
python3 -B score_retrieval.py "$KEYS" "$CHECKOUTS" "$LOGS"
```
