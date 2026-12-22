# Two independent Python review findings

These checks were performed on 22 December 2026 outside the six trial
tasks, after all model sessions. They use the [benchmark build](../transport/README.md)
of e6185f2 with Pyright 1.1.407. Both are failures to flag relevant
references. They do not explain the trial outcomes, since the model never
invoked the program.

## CPython callers absent from both queries

At CPython commit `2dc476bcb9142cd25d7e1d52392b73a3dcdf1756`,
`st refs Lib/functools.py:35:5` returned six uses of `update_wrapper`
in one file. It grouped the other 18 matches as other symbols, comments or
strings. It reported no manual checks. Repeating the query with the server
already loaded returned the same output.

In the checkout's own interpreter we used `sys.setprofile` while running
the seven upstream `TestUpdateWrapper` tests. The probe checks the identity
of the executing code object and its absolute source path. It recorded
eight distinct direct calls from `Lib/test/test_functools.py`, on lines
630, 658, 676, 693, 699, 702, 711 and 719. All seven tests passed. Neither
reference list contained any of those locations. This is a lower bound on
missed sites, not a complete count of uses across the tree.

The behavior is consistent with the server resolving imports to standard
library stubs. The runtime evidence establishes the mismatch regardless of
the server's cause. A conservative audit could flag unresolved same-name
uses when an imported module has both stub and checkout definitions.

## Django rename leaves a live string lookup

At Django commit `bc833e8883db4a333a6485d91637b78c85e2b13b`,
all 16 tests in `requests_tests.test_accept_header` passed before the
rename. On a disposable copy, `st refs django/http/request.py:736:9`
reported just one use of `MediaType.specificity`. Renaming it to
`match_specificity` with `st rename --write` changed the declaration and
one direct reference. Both commands reported no manual checks.

The suite then had **10 errors**. `HttpRequest.accepted_types` still asked
`operator.attrgetter` for the old attribute at `django/http/request.py:97`.
Updating only that literal restored all 16 tests. A reasonable fix is to
list the string for manual review when it appears in an attribute lookup.
Blindly renaming strings would risk unrelated edits.

## Reproduction

From the benchmark directory, after preparing the pinned fixtures and
benchmark binary, run

```sh
python3 -B review.py "$FIXTURES" cpython
python3 -B review.py "$FIXTURES" django
```

The probe prints each command's exit status and the observed results,
including the intentionally rechecked failing suite. It works on fresh
copies and does not submit model tasks.

## Stock follow-up on fdc6402

On 22 December I repeated both probes in the restricted worker with the
unmodified release build of
[fdc6402](https://github.com/marknefedov/structured-tools/commit/fdc64029223d7be589013ffc822e7731f820463a)
(SHA-256 `95cb678876fb8d0c1b5eaab7edd623f8207bc822570a9e825a1664abbace5b03`).
The executable ran directly at `/libexec/st`. The PATH resolved Pyright to
the regular npm installation and the invocation wrapper stayed unused.
The new build uses files for IPC and sends the settings event itself.

Cold queries with no prior process returned 30 uses in Django, six in
CPython and 86 in Go. All three included the independently selected
smoke-check location. Each server reported ready. This resolves both
startup failures on this host. The two correctness failures above persisted
with the same counts, including the cold and warm omissions, ten errors
after the default rename and recovery after the one-line correction.

To repeat the two Python checks on a freshly built stock binary use

```sh
python3 -B review.py "$FIXTURES" cpython --stock "$ST"
python3 -B review.py "$FIXTURES" django --stock "$ST"
```

These are local tool checks. No model sessions were run on the new build.
