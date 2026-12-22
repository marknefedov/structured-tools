# Independent review of st show

On 22 December 2026 I tested the stock release build of
[88cad21](https://github.com/marknefedov/structured-tools/commit/88cad217f80f1394c72e6e5e87e9f7307678622a)
on the [three pinned checkouts](../tasks.json). This was a tool review after
the pilot. No additional model trials were run. The executable's SHA-256 was
`60d0455ed2f213338a61148983f1477425883f3059e078ceb7259e54211fad8b`.

## Source and context

For each task I requested a declaration by name and then by file and line.
All 12 requests exited 0. All matched the full source span from Python's
AST or Go's parser, line for line. The table shows single name queries.
Timing includes process startup on a shared worker with concurrent work.
These observations do not measure a speedup.

| Task | Query after st show | Location in pinned repository | Lines printed | Bytes | Seconds |
| --- | --- | --- | ---: | ---: | ---: |
| B1 | Query.get_compiler | django/db/models/sql/query.py:358 | 36 | 2,646 | 3.56 |
| B2 | parse_duration | django/utils/dateparse.py:132 | 39 | 2,119 | 1.62 |
| B3 | TestLoader.getTestCaseNames | Lib/unittest/loader.py:210 | 36 | 2,300 | 1.84 |
| B4 | ZipFile.mkdir | Lib/zipfile/__init__.py:1903 | 66 | 3,493 | 2.03 |
| B5 | printer.exprList | src/go/printer/nodes.go:126 | 215 | 8,325 | 4.20 |
| B6 | Reader.readRecord | src/encoding/csv/reader.go:297 | 186 | 6,298 | 2.86 |

- B1 showed 12 of 30 production matches and six of 35 test matches. A few
  displayed call sites ended at the opening parenthesis. A bounded excerpt
  through the end of the argument list would help a migration.
- B2 included the parser and omitted the module-level regular expressions
  that define its behavior. Python profiling confirmed the call on line
  149 was str.ljust. The suggested callee was a template filter.
- B3 showed relevant tests. Profiling the upstream loader test identified
  builtins.dir on line 224. The tool suggested a method from ftplib.
- B4 showed six test lines calling os.mkdir. None called ZipFile.mkdir.
  The pinned interpreter ran TestWithDirectory.test_mkdir successfully
  and observed four direct calls on lines 3001, 3006, 3011 and 3021 in
  Lib/test/test_zipfile/test_core.py. Both queries omitted that test.
  The name and location queries reported 67 and 53 files left unsearched
  respectively. A module-name match in a test path should increase priority.
- B5 included all 12 local call sites in the first 12 examples, even though
  40 uses shared the name. The declaration of the options type and its flags
  would add more context than the suggested built-in numeric conversion.
- B6 mixed all three actual calls in encoding/csv with three methods on
  a different receiver in crypto/tls. Restricting the query with
  `--within src/encoding/csv` left exactly the three correct calls.
  For an unexported method, prioritize same-package matches and separate
  other packages as possible name collisions.

## Two concrete responses to the opening reads

[reading_examples.py](../reading_examples.py) renders the exact proposed text
from pinned upstream Git objects. The output contains source with line
numbers. No trial transcripts, post-edit code or model credentials are needed.
Run the following from the benchmark directory with FIXTURES pointing at
the directory containing the cpython and go repositories.

```sh
python3 -B reading_examples.py "$FIXTURES" baseline-B4-1
python3 -B reading_examples.py "$FIXTURES" baseline-B5-1
```

| Session | First three Bash results, characters | Proposed source view, bytes | SHA-256 of UTF-8 output with LF |
| --- | ---: | ---: | --- |
| baseline-B4-1 | 21,193 | 8,483 | `2356b06362cdfebee8fdd71a92c1d4badedc6e0c4e14f73f75278282dc808d16` |
| baseline-B5-1 | 15,145 | 8,285 | `f160adfdf08f0203aab3feaf7c8510992346eb1c4c63df779394d3345c9329d3` |

For B4, the second and third requests returned identical text. A direct
view of the method, the relevant fields, helper bodies and one exercising
test covers the main questions, including part of the fourth request.
For B5, the first two source ranges overlapped. The third source range
supplied the end of the function. Keeping the complete function, adjacent
type and flags, and all local call sites avoids those cuts.

These are retrospective selections based on [the commands](actions.csv).
They omit environment and repository status probes. They cannot establish
that the model would have issued fewer calls or solved the tasks faster.

## Recheck of the Python warnings

Both [earlier findings](review.md) now trigger manual review. With the
same pinned interpreters, language server and tests, the cold and warm
CPython queries each included all eight runtime-confirmed sites among ten
manual warnings on stderr. The machine-readable reference list on stdout
still omitted the eight sites. The seven upstream tests passed.

In Django both refs and rename marked the live attribute string for review.
The default rename wrote two edits and returned 0. The suite went from 16
passing tests to 10 errors. Updating the flagged string restored all 16.
A client that reads only stdout or trusts the exit code can still miss the
required action. A machine-readable count of unresolved sites would help.
