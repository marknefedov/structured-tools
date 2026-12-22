# Go and Python search evaluation

Prepared 22 December 2026 in response to [the proposed split](https://github.com/marknefedov/structured-tools/issues/32#issuecomment-7947440797),
before testing a build of `st find`. This evaluates retrieval on commit
subjects. It does not measure model performance. No trial is required.

| Repository | Search checkout | History ending at | Queries | Existing function targets |
| --- | --- | --- | ---: | ---: |
| golang/go | 34930886e8aaa3c860eaad314a4c1f006614cd9a | 01ca1818d219ff6f997ece77841609dd862382e8 | 100 | 347 |
| django/django | 065a4a4b8d55451c4ffba02e447faf9cf5e8d807 | 75c356457b9c742933124e6dc2eb7422135c5c30 | 100 | 214 |

For each repository the checkout predates the entire sample by construction.
It is the first-parent ancestor 430 commits back from the listed tip. Read
non-merge commits on that chain, newest first, until 100 have an eligible
target. Use the complete Git subject verbatim as the query. Titles may
contain subsystem names, issue numbers and symbol names.

## Ground truth

- Consider modified files with unchanged paths in src/ for Go and django/
  for Python. Exclude vendor, migrations, tests and testdata, generated Go
  files and files over 1,500,000 bytes. Use parent-side zero-context Git
  hunks. A replacement or removal must overlap a function. An insertion
  must be inside the function boundaries.
- Parse the parent and fixed search checkout independently with go/parser
  from Go 1.28rc1 and Python 3.12 ast. Go 1.27.5 rejected five historical
  file versions during preparation. The newer parser read them all. Use
  named top-level functions and methods with bodies, including decorators
  in Python. Omit ambiguous duplicate names within the same owner and file,
  and unnamed or init functions in Go.
- Match a changed declaration to the older checkout by file, owner and
  function name. Keep all matched declarations per commit. Among selected
  commits, 25 additional Go targets and eight Python targets did not exist
  under that identity at the search checkout. This emphasizes maintenance
  of existing code and misses pure additions and moves.
- Go had 79 skipped subjects without eligible changes and five with no
  match at the checkout. Django had 132 and three respectively. The 100
  selected subjects per repository are distinct. Sort by full SHA and
  alternate development and held-out rows, starting with development. Each
  split contains 50 queries per repository. Several commits can touch the
  same function.

## Scoring

Score the first four and first sixteen ranked declarations separately. A
hit requires the correct file and declaration, verified by the independent
name and source range. A snippet that merely mentions the function does
not count. Count each query once if any target is retrieved and also report
the fraction of all target occurrences retrieved. Repeated results consume
rank positions. Empty responses and command failures score zero and are
reported separately. Keep the two splits separate. If the interface exposes
fewer than sixteen ranks, report that limit explicitly.

These SHA-256 digests commit to the private manifests with the exact titles,
commit IDs, splits, target locations and exclusion counts.

| Dataset | SHA-256 |
| --- | --- |
| Go | `75a23fe34ec3b19080286c26c6f9922c09b1bfe3e9d5b557a286db330c8e7b70` |
| Django | `a4bc35b8bc78c48601bbb5dd93393f0b249bd0e640a5e250802a7a3041446759` |
