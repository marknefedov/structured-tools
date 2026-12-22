# Optional symbol tools on six large-repository tasks

On 22 December 2026, GPT-6.3-Astra passed **12 of 12** sessions without
`st` and **12 of 12** when it was listed. It **never invoked the tool**.
This pilot found no improvement from listing it. A perfect baseline leaves
no room to measure a higher pass rate here. We have no estimate of what
would happen if the model actually used the program.

[All attempts](runs.csv) · [Command audit](commands.csv) ·
[Baseline published before the optional arm](baseline.csv) ·
[Design and grading](../README.md) · [Call patterns](actions.md) ·
[How the shell baseline worked](shell-audit.md) ·
[Python checks](review.md) · [TypeScript checks](typescript.md) · [Show review](show.md) ·
[Search evaluation and show recheck](retrieval.md) ·
[Search comparison on 1d14d2f](retrieval-1d14d2f.md) ·
[Symptom-only search on 52d5cdb](symptoms.md) ·
[Independent Forge and T3 Code recomputation](dec22-recheck.md) ·
[Grouped search results on bc7428f](retrieval-bc7428f.md) ·
[Display review on aeedfee](retrieval-aeedfee.md) ·
[Independent new trial analysis plan](heldout-plan.md)

## Comparison

| Measure | Baseline | Listed |
| --- | ---: | ---: |
| Passed | 12/12 | 12/12 |
| Sessions invoking st, including help | 0 | 0 |
| Mean tokens including cached input | 56,838.83 | 53,582.58 |
| Median tokens | 58,594 | 53,097.5 |
| Total input | 670,570 | 631,613 |
| Of which cached | 532,467 | 494,478 |
| Total output | 11,496 | 11,378 |
| Total input plus output | 682,066 | 642,991 |
| Uncached input plus output | 149,599 | 148,513 |
| Mean elapsed seconds | 45.233 | 48.032 |
| Median elapsed seconds | 45.392 | 45.188 |
| Mean Bash calls | 4.75 | 4.50 |
| Other tool calls | 0 | 0 |

Mean token use fell 5.73%. Cached input accounts for 37,989 of the 39,075
tokens of difference (97.2%). Uncached input plus output fell 0.73%.
These are usage counts. They do not measure costs or establish a saving
from the tool. Mean time rose 6.2% and the medians were close. The baseline
ran first, so service load, caching and order can affect these comparisons.

All 24 scheduled attempts finished within the 600-second limit and passed
the scope, independent key and upstream checks on fresh copies. There were
no replacements, retries, missing measurements or session failures.
The wrapper logged no invocations, including help, and an independent
scan found no standalone `st` in the 111 Bash calls. All 24 sessions
used inline Python. Five Bash calls across four baseline sessions and ten
across seven listed sessions returned unsuccessful statuses. These include
exploratory commands. [commands.csv](commands.csv) preserves the counts by
attempt. Generate it with `python3 -B adoption.py "$RUNS" commands.csv`
from the parent directory using private events and a new output file.

## Matched outcomes

All 12 pairs were joint passes. There were zero joint failures and zero
discordant pairs. The estimates for joint passes and all observations
therefore coincide. Effects are listed minus baseline, averaged over both
repeats within task. Each cell under a repeat shows baseline / listed.

| Task | Repeat 1 | Repeat 2 | Δ tokens | Δ seconds | Δ Bash calls |
| --- | --- | --- | ---: | ---: | ---: |
| B1 | pass / pass | pass / pass | −4,453.5 | +16.4285 | −0.5 |
| B2 | pass / pass | pass / pass | +2,043.5 | +1.2065 | 0 |
| B3 | pass / pass | pass / pass | −13,277.5 | −0.9875 | −1 |
| B4 | pass / pass | pass / pass | +2,002 | +1.999 | 0 |
| B5 | pass / pass | pass / pass | −303 | +2.731 | 0 |
| B6 | pass / pass | pass / pass | −5,549 | −4.583 | 0 |

| Outcome | Mean paired Δ | Median paired Δ | Mean Δ omitting any one task | Two-sided sign-flip p |
| --- | ---: | ---: | ---: | ---: |
| Pass rate, percentage points | 0 | 0 | 0 to 0 | 1 |
| Tokens | −3,256.25 | −167.5 | −4,316.2 to −1,252 | 0.21875 |
| Seconds | +2.799 | +1.5275 | +0.073 to +4.276 | 0.46875 |
| Bash calls | −0.25 | 0 | −0.3 to −0.1 | 0.5 |

The descriptive sign-flip calculation enumerates all 64 sign assignments
to the six task effects. The paired median uses the 12 individual
differences. Neither a tie nor a large p-value demonstrates equivalence.
The sample covers only Django, CPython and Go. Results from other models
on other tasks are separate experiments.

## What was available

The [frozen design](../tasks.json) used `gpt-6.3-astra`, medium effort,
and codex-cli 0.172.0-alpha.2. The same Bash interface, prompts, tests,
limits and language servers were available in each pair. The extra inventory
line added 21 first-input tokens in every pair. No model was instructed to
use the program. Each session had its own workspace and processes.

The stock e6185f2 executable could not start its daemon here. A second
preflight exposed a Pyright initialization timeout. Neither preflight
involved a model. All 12 listed sessions had one [adapted build](../transport/README.md)
of e6185f231233c64b1dd15a2b37309f8421637404, frozen before that arm at
78a73050ac5f3f1ad81aeb58ed4d10e5e82529b8. It used named pipes for local
communication and an empty settings notification for Pyright 1.1.407.
All 13 integration checks and a cold reference lookup in each repository
passed before the arm began. The CSV records the binary digest in every
listed row. Later tool reviews are outside this dataset.
