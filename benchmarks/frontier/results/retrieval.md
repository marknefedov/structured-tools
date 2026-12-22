# Independent search evaluation on Go and Django

On 22 December 2026 I evaluated the stock release build of
[989cf7a](https://github.com/marknefedov/structured-tools/commit/989cf7a22fc8ae4a9971a5372238173d18622256)
under the [frozen plan](retrieval-plan.md). The binary's SHA-256 was
`a5aaa101fea5aa545b48941a60e7222a4f7baf2d0c93bf3601d859924307cef4`.
This evaluates retrieval from commit subjects. It adds no model trials
and cannot establish a change in model accuracy, adoption or token use.

## How often did find return a changed function?

On 100 held-out subjects, the first four results contained a target 45
times. The first 16 contained **all targets for 42 subjects, some for 28,
and none for 30**. Finding one relevant function often leaves work to do.

| Repository | Split | Queries | Any in 4 | Any in 16 | Right file in 4 | Mean seconds |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Django | Development | 50 | 21 (42%) | 33 (66%) | 35 (70%) | 0.59 |
| Go | Development | 50 | 30 (60%) | 39 (78%) | 35 (70%) | 1.13 |
| Django | Held out | 50 | 23 (46%) | 37 (74%) | 34 (68%) | 0.69 |
| Go | Held out | 50 | 22 (44%) | 33 (66%) | 33 (66%) | 0.82 |

Each target is an existing function or method changed by that commit.
The same function can count again on a different commit. Types, constants
and other results consume ranks, but only exact target spans earn credit.

| Repository | Split | Target occurrences | In 4 | In 16 |
| --- | --- | ---: | ---: | ---: |
| Django | Development | 94 | 24 (25.5%) | 45 (47.9%) |
| Go | Development | 202 | 46 (22.8%) | 86 (42.6%) |
| Django | Held out | 120 | 26 (21.7%) | 43 (35.8%) |
| Go | Held out | 145 | 24 (16.6%) | 49 (33.8%) |

Across the held-out queries, the top 16 covered **92/265 (34.7%)** target
occurrences. In 18 of the 30 complete misses, at least one result was in
the right file. In the other 12, no target file appeared. A file-level
follow-up may help with the first group. This sample favors maintenance
of existing code. See the [selection rules](retrieval-plan.md) before
comparing with evaluations that include changed types and constants.

## Largest complete misses on development queries

These are the two misses per repository with the most changed functions
that already existed on the search checkout. The numbers refer to the
development rows in [the complete log](retrieval.csv).

- [Go 2](https://github.com/golang/go/commit/04ddda32fcbe30d5018f68b0f0b495ec733904b9)
  concerned JSON error allocation. Seven results came from relevant files,
  yet all seven changed functions were absent. Options whose names contain
  “legacy semantics” took two of the first four positions.
- [Go 5](https://github.com/golang/go/commit/1029b87e952340e8f07dc5897f96b4c9fa2bf112)
  concerned cleanup in the two type checkers. All 16 results came from
  files named alias.go. None came from the files with the four changes.
- [Django 42](https://github.com/django/django/commit/c392a758e6d3764ca5414a42baaad5082475e20a)
  renamed a command. Thirteen results came from three admin UI files.
  The search missed all four targets and all of their files.
- [Django 40](https://github.com/django/django/commit/bef1986b9ae31fd19d84c933e5d351fdae949d0d)
  added support for a variable in a template tag. Six results came from the
  right file, starting at rank eight. None was one of the three targets.

## Audit trail

- [Capture](../retrieve.py) checked both private manifest hashes and clean
  Git snapshots. Each title was one argument to a fresh `st find` process.
  Queries ran serially on a shared Linux worker with RAM-backed checkouts.
  Times include startup. All 200 calls exited 0 and returned 16 production
  declarations. No empty responses, timeouts, retries or stderr warnings.
- Default output provides four source views and 12 more declarations.
  The separate tests section is excluded. On an extra unscored format
  check, `find -l` returned exactly the first 12 production declarations
  from default mode. Three held-out queries had their first hit at 13–16.
- I rechecked all 561 target occurrences against Python 3.12 ASTs and
  Go 1.28rc1 go/parser on the search snapshots. Each file and inclusive
  line range uniquely identified the expected qualified function. All
  matching top-four labels agreed. The [scorer](../score_retrieval.py)
  ignores snippet text. A parent class ending at the same line earns zero.
- [All 200 rows](retrieval.csv) use the one-based ordinal within each
  repository and split sorted by SHA. The hits columns count distinct
  targets, first is blank on a miss, file4 is a file hit, and stderr flags
  any diagnostic. Raw responses and private manifests stay outside Git.
  From the benchmark directory, run `python3 -B -m unittest test_score_retrieval`
  for [synthetic format and scoring tests](../test_score_retrieval.py).

With the frozen private inputs, the capture and scoring commands are
shown below. CHECKOUTS contains lookup-django and lookup-go. LOGS is a
new directory created by the capture script.

```sh
python3 -B retrieve.py "$ST" "$KEYS" "$CHECKOUTS" "$LOGS"
python3 -B score_retrieval.py "$KEYS" "$CHECKOUTS" "$LOGS"
```

## Recheck of show

I repeated the [earlier review](show.md) on the same six pinned source
targets by name and by location. A thirteenth call used the Django module
and function name together. All exited 0 with empty stderr. The range and
every numbered line of the main definition matched the independent parser
and source. For each target the different ways of asking produced identical
output. The table covers the name requests.

| Target | Lines | Bytes | Check against source or runtime |
| --- | ---: | ---: | --- |
| B1 | 37 | 2,817 | The two multiline calls now include arguments. Both still end in an ellipsis. |
| B2 | 72 | 2,965 | All three referenced regular expression definitions were present in full. The unrelated filter disappeared. |
| B3 | 42 | 2,419 | The spurious FTP method disappeared. The test module came first. |
| B4 | 69 | 3,594 | One of six shown test examples called the selected method. Previously none did. |
| B5 | 238 | 9,077 | All 12 package-local calls, the mode type and both relevant flags appeared. |
| B6 | 221 | 7,683 | All three package-local calls appeared. All three unrelated TLS methods disappeared. |

- For B1, Python's AST places the calls at lines 710–712 and 2156–2159
  of the SQL compiler. The [110-character limit](https://github.com/marknefedov/structured-tools/blob/989cf7a22fc8ae4a9971a5372238173d18622256/src/show.rs#L339)
  clips both before the final parenthesis. Keeping just the call expression
  could fit more of the arguments.
- Profiling again identified str.ljust for B2 and builtins.dir for B3.
  The three B2 assignments matched the names referenced by the function
  and their complete source spans. The extra module-qualified lookup
  returned the same output as the short name.
- For B4, the first test example was a real call in OverwriteTests.setUpClass.
  The next five examples used unrelated paths. The four direct calls
  in TestWithDirectory.test_mkdir were still missing. The search reported
  30 files left unsearched. The helper and type appeared as signatures
  with ranges. Reading their bodies still requires a follow-up.
  On the pinned CPython interpreter all 14 tests across OverwriteTests,
  TestWithDirectory.test_mkdir and Test_TestLoader.test_getTestCaseNames
  passed. Profiling confirmed all five call sites in the ZIP test module.
- For B5 and B6 I type-checked the pinned package sources with Go 1.28rc1
  go/types and compared method selections by object identity. Both lists
  of displayed line numbers matched exactly.
