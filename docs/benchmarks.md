# Benchmarks

## Astra with and without structured-tools

**Use structured-tools selectively.** Astra 6.3 needed less command and
result text for workspace-wide Rust tasks. Shell search was cheaper for
the three sets of directory-scoped questions. Final patches were identical.
The tasks, search scopes and servers differ, so language alone cannot
explain the difference.

| Assignment | Shell tokens | Start with tools, then verify | Exact results, shell → tools |
| --- | ---: | ---: | --- |
| Bevy callers | 11,356 / 7,668 | 5,241 | 15/16 and 16/16 → 16/16 |
| rust-analyzer callers | 5,508 / 6,259 | 3,939 | 16/16 both times → 16/16 |
| Django callers | 1,468 | 2,042 | 8/8 → 8/8 |
| TypeScript compiler callers | 1,548 | 1,888 | 8/8 → 8/8 |
| Go `net/http` callers | 751 | 1,135 | 8/8 → 8/8 |
| Bevy renames | 8,323 / 8,119 | 6,050 | 172/172 both times → 172/172 |
| rust-analyzer renames | 3,113 / 2,081 | 1,691 | 52/52 both times → 52/52 |
| Django renames | 2,075 | 1,691 | 25/25 → 25/25 |
| Gin renames | 1,709 | 1,419 | 24/24 → 24/24 |
| TypeScript renames | 1,277 | 2,281 | 34/34 → 34/34 |

The [README totals](../README.md#does-it-help-a-coding-agent) average the two
Rust shell runs. For navigation, the reduction was 40.4% against the average
and 34.1% against the fully correct shell run. The only miss was a partial
line list for `App::get_sub_app_mut`. Across the two Rust projects the sum
of first-command to last-result times increased from 36.7 to 43.9 seconds
for navigation and 24.7 to 39.8 seconds for editing. These timings exclude
index startup, initial planning and final answers. Hardware was shared.

### How the agents were tested

Each assignment used a fresh Astra 6.3 agent at medium reasoning. Both
groups could run shell commands, Git, ripgrep and scripts, with up to 14
rounds and 19,000 visible characters per round. The second group started
with `incoming_calls` or `rename_symbol` through a shell wrapper over live
MCP that accepted batches. Servers were already running. The agents
could then check and correct their work with any allowed shell command.
On four other Rust assignments where the tools were optional, only one
agent invoked them.

We counted each command and its visible output once with `o200k_base`.
This excludes instructions, catalog loading, client framing, repeated
history, caching, reasoning and final answers. It measures the amount of
text exchanged with tools. It cannot establish billed token savings,
an accuracy advantage across models, or typical performance in an IDE.

The Rust agent runs used [a3fd048](https://github.com/marknefedov/structured-tools/commit/a3fd048faae740f4af695f1a2926aece4899fdc5),
before automatic source checks. Bevy navigation used four features selected
after earlier misses. In a separate default-feature trial, Astra used
source searches to recover the omissions and got 16/16 with 6,033 tokens.
The other languages used the new checks before the final change to scan
the source subtree first. These are small, selected batches with one run
per condition outside the repeated Rust controls.

### Repeating the agent tasks

Keep the [navigation key](../benchmarks/navigation.csv) and
[edit key](../benchmarks/renames.csv) outside the agent's checkout.
Use the revisions below and a fresh checkout for each assignment.

- **Navigation.** Give the agent the target names and defining files. Count
  distinct direct call lines (path plus one-based line) and files. Include
  aliases. Exclude declarations, comments, strings, unrelated names and
  functions passed as values. For Rust include all tracked Rust source,
  tests, examples and conditional code. Also ask for the exact call lines
  in each specified file. See [the Rust targets](#how-to-repeat-the-comparison).
- **Scoped navigation.** Ask for the declaration line instead of the
  specified file's call lines. For Django use `django/utils/html.py` and
  search `django/**/*.py`. For TypeScript use `src/compiler/path.ts` and
  `src/compiler/**/*.ts`. For Go use `request.go`, `cookie.go`, `http.go`
  and `server.go` in `net/http` and search only that directory's non-test
  Go files. All three values must match the source key for a point.
- **Editing.** Give only the four name pairs per project and the defining
  files (Gin uses `utils.go`). Update all uses in tracked source, including
  imports, tests and examples. Preserve comments, strings, unrelated names,
  whitespace and line endings. Each listed line has one substitution. We
  compared the entire changed file set and file bytes against those edits.
  Scores count substitutions. This did not test compilation or runtime behavior.

### What the automatic checks found

In a separate replay, default rust-analyzer results contained 316 of 323
expected call lines. The [review block](mcp.md#reviewing-possible-omissions)
flagged all seven missing Bevy lines and one unrelated `SubApp` method.
The four targeted features restored 323/323, with the same extra warning.
For the Rust renames, the server covered 221/224 changes. The review
flagged all three missing edits along with unrelated text. The agent
editing scores above include manual corrections.

The TypeScript rename missed uses in `src/harness/vpathUtil.ts` and
`src/testRunner/unittests/paths.ts`. A source-first replay flagged both
files, including one string that should stay unchanged. It reported a
partial scan on this checkout of over 74,000 tracked files. Review matches
are candidates for inspection. They never add edits.

## Language server checks

The [Python probe](../benchmarks/probe.py) checks five functions per
checkout against known declaration and use lines. The first run passed
**308 of 315 checks** on Linux x86-64. These are targeted checks. A pass
can still miss other references, callers or edits.

| Project and revision | Server | First pass | Misses |
| --- | --- | ---: | --- |
| [Bevy](https://github.com/bevyengine/bevy/tree/477989b499decacf02fc2ad42d44ac87582ff893) | rust-analyzer 1.100.1 | 45/45 | None |
| [rust-analyzer](https://github.com/rust-lang/rust-analyzer/tree/ff273878e4617eb21b16406673b1fa4faa5b6632) | rust-analyzer 1.100.1 | 45/45 | None |
| [Django](https://github.com/django/django/tree/56b3b1bf02099ec86c6a4ef7ed17dd674689cedd) | Pyright 1.1.414 | 41/45 | `avoid_wrapping` references, enclosing symbols, callers and rename preview |
| [TypeScript 5.9.3](https://github.com/microsoft/TypeScript/tree/c63de15a992d37f0d6cec03ac7631872838602cb) | typescript-language-server 5.1.3 | 42/45 | `isRootedDiskPath` definition, references and enclosing symbols |
| [Go 1.27.5](https://github.com/golang/go/tree/go1.27.5/src/net/http) | gopls 0.25.0 | 45/45 | None |
| [Gin](https://github.com/gin-gonic/gin/tree/c46982bef4e631cd6e8af239a581325625c73dcc) | gopls 0.25.0 | 45/45 | None |
| [fmt](https://github.com/fmtlib/fmt/tree/0da31ba0160b5fc08a0bccb850a33e2542f4b46e) | clangd 22.1.1 | 45/45 | None |

The probe waits for one nonempty reference list before scoring, then
runs without retrying scored calls. `definition` must find the declaration
from a use. `references` and `rename_preview` must include both locations
and the preview must use the requested name. `referencing_symbols` and
`incoming_calls` must include the selected use. `find_symbol` checks the
name and range, `read_symbol` checks source against disk, `hover` checks
the name and `document_highlights` checks the declaration.

### Does repeating the query help?

In separate two-pass sessions, some initial misses disappeared. Simply
receiving a reference list does not mean that the whole index is ready.

| Project and server | Pass 1 | Pass 2 | Remaining misses |
| --- | ---: | ---: | --- |
| TypeScript, typescript-language-server | 42/45 | 45/45 | None |
| Django, Pyright | 41/45 | 45/45 | None |
| Django, Pyrefly 1.5.3 | 33/45 | 45/45 | None |
| Django, BasedPyright 1.40.2 | 42/45 | 42/45 | Three rename previews |
| Django, ty 1.4.0 | 43/45 | 43/45 | Two hover responses lacked the name |

### Structural edits

A separate `--structural` run tests the same 35 targets with `dry_run`.
For `insert_before_symbol`, `insert_after_symbol` and `replace_symbol_body`
it checks the destination, exact range and replacement against the symbol
outline and source on disk. This checks consistency with the server's
outline. It does not evaluate whether generated code would compile.
`safe_delete_symbol` must refuse every target because each has a known use.

Before the extra deletion check, the broker would have allowed four
deletions on both passes. Pyright missed outside references to `escapejs`,
`avoid_wrapping` and `strip_spaces_between_tags` in Django. The TypeScript
server missed `isDiskPathRoot`. No files were deleted.

After the fix **140/140 checks passed on each of two passes**. On the
first, language server references blocked 33 deletions. The source scan
blocked `escapejs` and `isDiskPathRoot`. On the second, references blocked
all 35. Timing can change which check catches a use. A mere timeout or
server error does not count as a successful refusal. The scan can also
block legitimate deletions because of homonyms or incomplete coverage.

### Running the probe

Build with `cargo build --locked` and put the selected language server
on `PATH`. Use an isolated, trusted checkout without an attached editor.
The script uses the Python standard library and prints one JSON record
per check, including elapsed milliseconds and response bytes on success.
Only the primary MCP block can satisfy a check. Review hints do not count
as correct locations.

```sh
export STRUCTURED_TOOLS="$PWD/target/debug/structured-tools"
python3 benchmarks/probe.py typescript /path/to/TypeScript --passes 2
python3 benchmarks/probe.py django /path/to/django --server pyrefly --passes 2
python3 benchmarks/probe.py bevy /path/to/bevy --structural
```

Use `--help` for the project names. For the Rust runs we set `checkOnSave`
to `false` and `numThreads` to `4` with default Cargo features. For fmt
we put `-std=c++17`, `-Iinclude` and `-xc++` on separate lines in a root
`compile_flags.txt`. For Go we used a disposable Go toolchain copy,
set `GOROOT` to it and passed its `src` as the root, copying `_go.mod` to
`go.mod` there. Go dependencies were offline. Server versions, caches,
dependencies and scheduling can change the results.

### Small cross-language fixtures

In a separate check on tiny projects with two calling files, a homonym
and a string literal, all ten servers passed coordinate-based references,
definition and caller context after warming up. Seven returned a diagnostic
for a deliberately undefined name. rust-analyzer, pylsp and Jedi returned
none in this run. Eight produced an exact applied rename. Jedi's edit was
blocked for an unverified version. BasedPyright changed the declaration
alone. pylsp resolved references by position but missed the name lookup.
See [call hierarchy support](#tool-selection-and-server-support) below.

## Finding call sites in Bevy and rust-analyzer

The following fixed-evidence experiments used the earlier Rust build.
They isolate how much text agents have to read without interactive searches.

Use [compact incoming calls](mcp.md#call-lines-by-file) for questions about
**where** a function is called. Keep the full response for caller names and
precise ranges. Use `referencing_symbols` for uses beyond calls.

## What changed the answers?

We tested 16 targets in each repository. For each target, Astra 6.3 had to
count distinct call-site lines across the repository, count the files
containing those calls and list the exact lines in a specified file. All
three answers had to match. The [earlier reading test](../README.md#astra-63-code-navigation)
asked only the first two questions for half of these targets.

| Evidence | Default Cargo features | With four Bevy features | Evidence tokens with four features |
| --- | ---: | ---: | ---: |
| Compact references | 28/32 | 32/32 | 8,082 |
| Call lines grouped by file | 28/32 | 32/32 | 4,106 |
| Grouped lines plus totals (experiment) | 28/32 | 32/32 | 4,491 |

Grouping reduced reading volume. Adding totals cost another 385 tokens
without changing any answer. The accuracy gain came from indexing the
right code. The default configuration missed seven lines across four
methods. [These Cargo features](configuration.md#cargo-features) restored them.

| Bevy module | Affected methods on `App` | Missing lines |
| --- | --- | ---: |
| [CI testing](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_dev_tools/src/ci_testing/mod.rs) | `is_plugin_added` | 2 |
| [Meshlets](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_pbr/src/meshlet/mod.rs) | `get_sub_app_mut` | 1 |
| [DLSS](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_anti_alias/src/dlss/mod.rs) | `sub_app_mut`, `sub_app` | 4 |

The features were chosen after inspecting the misses. This is a targeted
retest. Agents did not discover the configuration on their own.

## Tool output

With the four features enabled, the compact call results matched the source
key for all 323 distinct target, file and line combinations. The full
hierarchy includes caller details. Reference lists can also include imports.

| Successful MCP text payloads | Bevy | rust-analyzer | Total tokens |
| --- | ---: | ---: | ---: |
| Full `incoming_calls` | 28,031 | 14,253 | 42,284 |
| Compact `referencing_symbols` | 4,730 | 2,810 | 7,540 |
| Compact `incoming_calls` | 2,456 | 1,108 | 3,564 |

These counts exclude question labels. The evidence table includes them.
Full results include absolute paths, so checkout locations affect the totals.
We used tiktoken's `o200k_base` on Linux x86-64 with rust-analyzer 1.100.1.
Neither table measures total model usage, cost, latency or editing success.

## Tool selection and server support

On the earlier build, shorter argument descriptions reduced the serialized 24-tool
catalog from 5,504 to 4,674 tokens. In a separate check, two fresh Astra
agents each saw one catalog and proposed MCP invocations for 16 requests.
Both selected the intended tools for all 16. With the new catalog, Astra
chose compact output for both file-and-line requests and full output for
caller names. Clients decide how much of the catalog enters model context.

The current static catalog takes 4,769 tokens. The initial
[agent catalog](mcp.md#on-demand-tools) uses 1,522 (68.1% fewer), counting
compact JSON of the `tools` array. We also verified broker and server PID
reuse on Bevy and rust-analyzer after a 0.4-second disconnect with a
six-second grace period. A repeated query took 0.18 and 0.22 seconds,
respectively. First queries with existing build artifacts took 40.63 and
22.86 seconds on this machine.

We also tested a small project per language with two calling files, an
unrelated symbol of the same name and a string containing the name. After
indexing, compact `incoming_calls` returned the two expected lines with
rust-analyzer, gopls, clangd, typescript-language-server, Pyright,
BasedPyright, Pyrefly and ty. On this fixture pylsp and Jedi Language
Server rejected call hierarchy requests. `referencing_symbols` returned
the expected uses on all ten servers after filtering a declaration
echoed by Jedi. This checks one example per server.

## How to repeat the comparison

Check out the revisions linked below. Query each name in its defining file
with the three MCP formats above. Run Bevy first with default Cargo features,
then with the four project-specific features. Restart the server between
configurations and wait for indexing. Count the text of one successful
response per target and format.

- [Bevy App](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_app/src/app.rs)
  — `set_runner`, `plugins_state`, `sub_apps_mut`, `insert_sub_app`,
  `remove_sub_app`, `edit_schedule`, `should_exit`, `is_plugin_added`,
  `get_sub_app`, `get_sub_app_mut`, `sub_app_mut`, `sub_app`,
  `get_added_plugins`, `add_boxed_plugin`, `init_schedule`, `set_error_handler`.
- [rust-analyzer syntax](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/syntax/src/algo.rs)
  — `ancestors_at_offset`, `skip_whitespace_token`, `least_common_ancestor`,
  `least_common_ancestor_element`, `neighbor`, `previous_non_trivia_token`,
  `next_non_trivia_token`, `non_trivia_sibling`.
- [rust-analyzer IDE helpers](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/ide-db/src/helpers.rs)
  — `pick_best_token`, `pick_token`, `mod_path_to_ast`,
  `mod_path_to_ast_with_factory`, `visit_file_defs`, `lint_eq_or_in_group`,
  `is_editable_crate`, `get_definition`.

We built a separate answer key from whole-word Rust source matches. We
checked call syntax and excluded declarations, comments, imports and unrelated
methods with the same name. Tests, examples and conditional code counted.
For each target we asked about the file with the most call lines, breaking
ties by path, or the defining file for zero calls.

Six fresh agents at medium reasoning each read one 32-question batch with
one format and configuration. No extra searches or scripted counting were
allowed. For these examples, agents reading compact references were told
that entries ending in `-` were imports. In general that marker means only
that no enclosing symbol was found. The grouped batches used a projection
of real call hierarchies. We then verified that the compact MCP output
matched the projection. These selected questions cover one navigation task.
