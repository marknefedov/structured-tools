# Small-model pilot

Qwen3 4B Instruct 2507 made more exact Rust edits when it could delegate
a rename to rust-analyzer. The result was strongest on names shared by
unrelated code. It did not carry over to the Python rename tasks.

| Task | Text only | With MCP actions | Runs using a semantic action | Model tokens, text → MCP |
| --- | ---: | ---: | ---: | ---: |
| Rust rename | 7/20 | 15/20 | 15/20 | 10,643 → 10,964 |
| Python lookup | 4/8 | 6/8 | 0/8 | 2,806 → 3,261 |
| Python callers | 0/8 | 0/8 | 0/8 | 1,317 → 1,724 |
| Python rename | 2/8 | 2/8 | 8/8 | 10,813 → 18,010 |
| Python total | 6/24 | 8/24 | 8/24 | 14,936 → 22,995 |

[Paired results](trials.csv) are a projection of the original v0.2.0
experiment logs. Each task has a text-only row (`base`) and a row with
extra actions (`mcp`), matched by seed. The model ran locally on CPU
with llama.cpp, Q4_K_M weights and temperature zero. Counts include
input and output reported for all model requests, even on failures and
cache hits. They cannot be compared directly to Astra's command and
output text counts.

## What the model did

Rust used [this source revision](https://github.com/marknefedov/structured-tools/tree/f1b5a7526464c60c19eea9c9bc840c2b379c6349).
Each fresh copy had one rename from `name` to `bench_name`. Both
conditions provided the same sorted whole-word matches under `src`,
the target declaration and prefilled arguments. The model could replace
whole words, replace call-shaped matches, or select numbered lines. The
additional option was `["rename_symbol"]` using rust-analyzer. This was
a choice among explicit actions, with a 96-token response limit and a
newline stop. It did not test discovery from a CLI name.

`correct` requires one valid JSON operation and an exact match of the
resulting Rust source against separately labeled edits. The MCP arm alone
passed ten pairs and the text arm alone passed two. All 15 valid MCP
invocations succeeded. `extra_matches` marks the seven targets where
call-shaped text search included unrelated lines. Those scored 0/7 vs
6/7. This subgroup was defined by the search results. `leading_json`
rescored the same replies by allowing prose after a valid first array.
Scores changed to 11/20 vs 17/20. Malformed actions with extra arguments
do not count as calls.

Python used eight small fixtures with aliases, repeated names, strings
and comments. Agents had up to five turns with read, search and replace.
The extra actions wrapped `read_symbol`, `referencing_symbols` and
`rename_symbol` through ty. `semantic_calls` counts parsed semantic
actions, including failed attempts. Answers required exact JSON lists
in any order. Renames required exact final files. All eight caller
answers in each arm were guesses. The extra lookup successes came from
ordinary reads. The scripts exposed short action signatures, so users of
a full MCP catalog may pay different costs.

## Check the totals

Run from the repository root with Python 3. The CSV supports paired
comparisons and sensitivity checks. It contains recorded verdicts and
usage, without model weights, raw conversations or the original runner.

```python
import csv
from collections import defaultdict

groups = defaultdict(list)
with open("benchmarks/qwen/trials.csv", newline="") as stream:
    for row in csv.DictReader(stream):
        groups[row["language"], row["arm"]].append(row)

for key, rows in groups.items():
    print(key, len(rows), sum(int(r["correct"]) for r in rows),
          sum(int(r["semantic_calls"]) > 0 for r in rows),
          sum(int(r["tokens"]) for r in rows))
```

The tasks were selected, small and correlated. The [Astra trials](../behavior/README.md)
used different tasks, interfaces and software versions. These studies
cannot determine a cutoff by model size.
