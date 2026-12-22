# Finding changed functions from symptoms alone

On 22 December 2026, both `st find` and a simple count of `rg` matches
found a changed function for **the same two of six symptoms** in their
first 30 results. The count ranked both hits earlier. I would hold off
on model trials for this use of `find`.

## What counted as a hit

I selected six merged fixes from two large public projects and wrote a
symptom for each before searching. All six upstream regression checks
failed on the parent with the regression tests added and passed on the
fix. Two failures surfaced outside the package with the implementation
change. I identified 12 existing function or method bodies touched by the
fixes using parent-side diffs and language parsers. This proxy includes
incidental edits and gives no credit for alternative repairs.

The [plan and private manifest digest](https://github.com/marknefedov/structured-tools/blob/9d6e6c66314b1141e3f63d8714dff53d3afe099b/benchmarks/frontier/results/frozen-plan.md)
predate the searches. Each method received the same words and the same
production sources from each parent. The baseline counts case-insensitive
literal matches from `rg` inside independently parsed function spans.
The [stock build](https://github.com/marknefedov/structured-tools/commit/52d5cdbb154e6c7554f161a781ef29bf54aec75d)
returned 30 rows per symptom. In the main comparison every row consumes
a rank, including classes and other nonfunctions.

## Aggregate results

Each cell under a cutoff counts symptoms with at least one target function
through that rank. Mean reciprocal rank averages the reciprocal of the
first hit's rank across all six symptoms, with zero for misses through 30.

| Method | Top 4 | Top 16 | Top 30 | Mean reciprocal rank through 30 |
| --- | ---: | ---: | ---: | ---: |
| `st find -l` | 1 | 2 | 2 | 0.117 |
| `rg` occurrences per function | 2 | 2 | 2 | 0.208 |
| Keep only functions from the 30 listed by `st` | 2 | 2 | 2 | 0.167 |
| Count each distinct `rg` term once per function | 1 | 2 | 2 | 0.200 |

Both primary methods recovered 2 of the 12 individual targets through
rank 30. A second implementation recounted matches directly from source
and confirmed the aggregate scores. Ranks beyond 30 remain unknown for
`st`.

**Exploratory file check.** I also checked whether any row came from a
file containing a target, regardless of which function it showed. In the
first 16 rows `st` found such a file for 4 of 6 symptoms and `rg` for 3.
Through 30 the counts were 5 and 3. Rows from the same file consume separate
ranks. This outcome was added after scoring. It suggests checking whether
the tool can narrow the search within a promising file. It gives no
estimate of a model's success rate or token use.

## Attempt accounting

Six `rg` searches and six valid `st` searches completed. Two additional
initial `st` invocations in extracted trees picked up an enclosing Git
root, warned about partial results and returned paths outside the corpus
with exit status zero. I retained those attempts as invalid, isolated
the roots and repeated only those two searches with unchanged queries
and sources. I verified the file lists for all six pairs. No model ran.

These six fixes were selected retrospectively. The tasks and individual
results stay private to preserve their value for independent evaluation.
