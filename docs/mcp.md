# MCP tools

[Register a stdio server](editors.md#register-the-mcp-server) once per client.
Run `structured-tools` or `structured-tools --agent`. Both return JSON as MCP text
content. Available operations depend on the language server for the file.
The symbol tools take inspiration from [Serena](https://oraios.github.io/serena/01-about/035_tools.html).

## On-demand tools

With no arguments, `tools/list` always includes all 25 operations. Use
this mode for clients that cache the initial list.

`structured-tools --agent` starts with `find_symbol`, `read_symbol`,
`incoming_calls`, `references`, `diagnostics`, `rename_symbol`
and a loader. Its `tool` argument lists the 19 other names. For example,
to make `definition` available, send these `tools/call` parameters.

```json
{"name":"load_tool","arguments":{"tool":"definition"}}
```

The server advertises `tools.listChanged` and sends
`notifications/tools/list_changed` when a name becomes available.
Refresh `tools/list` and call the operation by its own name. The loader
never executes a tool. Each operation retains its schema and permission
hints. Calling a hidden tool directly fails. Loaded names last for the
stdio session and are private to it. Loading a tool takes no project
arguments and starts no broker.

Agent mode also [keeps the broker warm](sharing.md#broker-lifecycle-and-limits)
between sessions. This timeout can be configured independently of the tool list.

## Choose a project and file

One MCP process can serve multiple repositories and worktrees. It connects
to a broker only when a call targets a project.

- **`path`** selects a file. An absolute path is easiest across repositories.
  Project discovery prefers the nearest Git worktree, then the most specific
  matching client workspace, then the nearest `.structured-tools.json`, then
  the file's directory.
- **Relative paths** use client folders from `roots/list`, refreshed on
  `notifications/roots/list_changed`. With multiple folders the path must
  match exactly one. With no folders, the working directory is the base.
- **`root`** selects an explicit project directory for one call. If you also
  supply a path, it must be inside that root. Client workspace folders help
  resolve paths but do not restrict access to other projects.
- **`server`** selects one language server by name. All project tools except `status`
  accept it. Otherwise [server routing](configuration.md#server-selection)
  chooses the server or servers.

All project tools accept `root`. All require `path` except `status`, workspace
`find_symbol` and `restart_language_server`. If a workspace query is ambiguous,
pass a path to a file in the intended project.

## Sessions

| Tool | Arguments | Result |
| --- | --- | --- |
| `status` | Optional `path`, `root`, `include_available` | List connected projects or inspect a specific broker. |
| `restart_language_server` | `path` or `server` | Restart a headless language server. Refused while an editor is attached. Supply a path to distinguish multiple workspaces. |

Without a path or root, `status` lists `projects`, `client_roots` and
`shim_pid` without starting a broker. For project details, use a call like
this one. The examples show the `params` object for MCP `tools/call`.

```json
{"name": "status", "arguments": {"path": "src/main.rs"}}
```

Look for `broker_pid`, `servers`, `sessions` and any `warnings`. Each session
reports `pid`, `server`, `executable`, `root`, `editors`, `open_documents`,
`encoding` and `private`. A positive `editors` count means the session has an
editor attached. Set `include_available` to `false` to skip discovery of
additional installed servers. For servers that send `experimental/serverStatus`,
sessions also report `indexing` and `health` when available. A missing field
means unknown. Even an idle server may exclude files from the active build.

## Symbols and search

| Tool | Arguments | Result |
| --- | --- | --- |
| `symbols` | `path` | File symbol hierarchy and ranges. |
| `read_symbol` | `path`, `name`, optional `format`, `context` | Exact source text, with optional metadata, call relationships and diagnostics. |
| `find_symbol` | `query`, optional filters below | Matching symbols in a workspace or file. |

`find_symbol` searches the workspace by default. Set `scope` to `"file"` and
provide a path to search one file. Use `kinds` for an array of LSP SymbolKind
numbers (1–26) or names such as `"function"`. Use `depth` (0–32) for nested
children, `include_body` for source text and `limit` (1–500, default 100)
to cap results.

This example finds `Group` and its immediate children in the current repository.

```json
{"name": "find_symbol", "arguments": {"path": "src/mux/group.rs", "scope": "file", "query": "Group", "depth": 1}}
```

Read-only name lookups can match `axis` when clangd reports `Box::axis`,
or `Get` when gopls reports `(Box).Get`. For Go receivers, `Heap/Delete`
and `Heap.Delete` both match `(*Heap[T]).Delete`. An exact top-level name takes precedence
over a qualified fallback. If an interface member and a receiver method
share a short name, qualify the lookup to avoid selecting the interface
by accident. A leading slash requires an exact path. Edits and rename
previews still require the server's spelling.

### Compact symbol results

`read_symbol` and `referencing_symbols` default to `"format": "compact"`.
Both still return JSON. To keep the response shape from v0.2.0, pass
`"format": "full"` on each call that needs metadata.

By default, `read_symbol` returns just the `source` field, preserving the symbol's exact
text. Full results also include its name, name path, kind and ranges.

```json
{"source":"fn total() -> u32 { 42 }"}
```

To read related definitions from one snapshot, pass an array of 1–16
distinct names. The response is an array in request order. Each entry
contains `source` or `error`. `format:"full"` adds the resolved path and
ranges to successful entries. Use a single name for `context:true`.

```json
{"name":"read_symbol","arguments":{"path":"src/symbols.rs","name":["resolve_rows","selection"]}}
```

The shell equivalent prints a one-based line range, resolved name and
body per match. A failed name sets a nonzero exit status and leaves other
matches on stdout. Without names, `read` lists up to 80 top-level symbols
and methods. `--match` searches names case-insensitively, including fields
and locals. Include a slash to search full paths.

```sh
structured-tools read src/symbols.rs --match resolve
structured-tools read src/symbols.rs resolve_rows selection
```

`referencing_symbols` returns one string per reference in server order.
The line number is **one-based** for display. The final field is the
innermost enclosing symbol's name path, or `-` when none is available.
Files in the project use relative paths with forward slashes. Other
locations keep their URI. Multiple occurrences on the same line can
produce identical entries. No references gives an empty array.

```json
["src/cart.rs:18 Cart/checkout","src/main.rs:7 main"]
```

For machine-readable locations, zero-based ranges and the enclosing symbol
object, request the full result. The following example uses a name target.

```json
{"name":"referencing_symbols","arguments":{"path":"src/lib.rs","name":"total","format":"full"}}
```

### Understand a function

When the question involves behavior across functions, ask for context.

```json
{"name":"read_symbol","arguments":{"path":"src/edits.rs","name":"extract","context":true}}
```

The result keeps `source` and adds `context.line` (the declaration),
`callers` (usage lines when available, otherwise the caller declaration),
`callees` (declarations) and `diagnostics` intersecting this symbol.
Lines are one-based. Same-file relationships appear first. Each list
shows up to 12 items, each up to 200
characters. A caller shows up to nine call positions. An ellipsis marks
truncation. Use the individual tools when you need complete ranges.

This query shares one call hierarchy preparation and checks only the
selected server. Once the source is available, extra queries share a
four-second budget. Errors appear in the affected field or in
`hierarchy_error`. An empty list means the server reported no items.
Use `diagnostics` for auxiliary servers and run tests for behavior.
Plain reads skip this extra work.

## Navigation and inspection

Where a tool requires a **Target**, choose one way to identify the symbol.

- `name` — a unique symbol name or hierarchical path such as `impl Group/attach`.
  Prefix it with `/` to require the complete path from the file root. Ambiguous
  names fail. The position comes from `selectionRange` or, if absent, `range.start`.
- `line` and `character` — a zero-based line and UTF-16 column.

| Tool | Arguments | Description |
| --- | --- | --- |
| `definition` | `path`, Target | Go to definition. |
| `type_definition` | `path`, Target | Go to type definition. |
| `implementations` | `path`, Target, optional `format` | Find implementations. |
| `references` | `path`, Target or `names`, optional `format`, `within`, `exclude_tests`, `coverage` | [Reference views](#reference-views) include the declaration by default. |
| `referencing_symbols` | `path`, Target, optional `format` | Find references (excluding the declaration) and their enclosing symbols. See [compact symbol results](#compact-symbol-results). |
| `hover` | `path`, Target | Type signature and documentation at target. |
| `signature_help` | `path`, Target | Parameter signatures at a call site. |
| `document_highlights` | `path`, Target | File-local occurrences (read/write kinds when provided by the server). |
| `type_hierarchy` | `path`, Target, optional `direction` (`"both"` default \| `"supertypes"` \| `"subtypes"`) | Direct supertypes and/or subtypes. |
| `incoming_calls` | `path`, Target or `names`, optional `within`, `exclude_tests`, `summary`, `format`, `verify` | [Call lines by file](#call-lines-by-file) by default, or full caller details. |
| `outgoing_calls` | `path`, Target | Direct callees for each prepared call-hierarchy item. |

### Compact implementation and reference locations

`implementations` and single-target `references` keep the full language-server result
by default. Use `"format":"compact"` for sorted, distinct one-based lines
by file. An empty array becomes `{}`. A null result stays null. For
location links, the line comes from the target selection range. Use full
results for columns, ranges and multiple hits on the same line.

For example, load `implementations` on demand to find methods satisfying
an interface. On Go 1.27.5, from the toolchain's `src` directory, query
`http.Handler.ServeHTTP` with these parameters.

```json
{"name":"implementations","arguments":{"path":"net/http/server.go","line":89,"character":2,"format":"compact"}}
```

### Sampling the impact of an edit

```sh
structured-tools impact uint256.go
structured-tools impact uint256.go Int.Add Int.Mul
```

The first command maps unstaged Git hunks to the file's outer functions,
methods, constructors, variables and constants. It needs a tracked file
and saved editor changes. For an untracked or staged file, pass names as
in the second command. You can also request the same sample by name in MCP.

```json
{"name":"references","arguments":{"path":"uint256.go","names":["Int.Add","Int.Mul"],"format":"impact"}}
```

Each result favors distinct files and simple assignments with a nearby
use of the result. A suffix such as `+3 normalize(v)` means the name
appears three lines later, within an eight-line search. It is a spelling
hint. Control flow and aliasing are unchecked. Test classification uses
the path. `omitted` counts additional reference lines, including any
`unavailable` lines the tool could not inspect.

The CLI exits nonzero for failed lookups, unavailable lines, unmapped
hunks or more than 16 changed symbols. Normal sampling alone is successful.
A successful lookup can return zero uses even with real callers. Check text
matches, indirect dispatch and the active build. Use [reference views](#reference-views)
for a fuller list and run the relevant tests.

### Reference views

Use `references` when a value can be passed around or several types share
a method name. Agent mode exposes `references` immediately. Load
`referencing_symbols` only when you need the enclosing symbols.
For example, from a Go toolchain's `src` directory, request these arguments
or use the equivalent shell command.

```json
{"name":"references","arguments":{"root":".","path":"math/big/rat.go","name":"(*Rat).Mul","within":"math/big","format":"usage"}}
```

```sh
structured-tools refs math/big/rat.go '(*Rat).Mul' --root . --within math/big --usage
```

| Shell option | MCP format | Result |
| --- | --- | --- |
| Default for `refs` | `occurrences` | File to one-based line numbers. Two distinct start columns on the same line give two entries. |
| `--source` | `sites` | `sites` maps each file to rows of `[line, byte columns, text]`. Columns count UTF-8 bytes from one on the untrimmed line, including indentation. |
| `--usage` | `usage` | Requests references without the declaration. `call_like` groups identifiers followed by an opening parenthesis on that line. `other` preserves the remaining occurrences, including callbacks. |
| `--usage-source` | `usage_source` | Same split, plus `other_sites` with one `[line, text]` per line with other uses. The `other` arrays still count every occurrence. |
| Separate `impact` command | `impact` | Sample up to three `uses` and two `tests` with paths, line numbers and excerpts. |

For a batch, supply 1–16 distinct `names` from a single file instead of
a name or coordinates. MCP returns a map keyed by the supplied names.
The default batch format is `occurrences`. Batches also accept `sites`,
`usage`, `usage_source` and `impact`. One document outline serves the batch, with
two requests in flight at most. A failed symbol gets an `error` entry
alongside successful results. The CLI uses the map for multiple names
and keeps the original unwrapped result for a single name.

```sh
structured-tools refs uint256.go Int/Add Int/Mul --usage-source --exclude-tests
```

```json
{"name":"references","arguments":{"path":"uint256.go","names":["Int/Add","Int/Mul"],"format":"usage_source","exclude_tests":true}}
```

Use `--coverage` or `"coverage":true` to wrap the response in `results`
and `coverage`. This reports the answering server and its root. The
`indexing` field is true or false if the server reported activity, and
null if unknown. Even an idle server may lack compilation commands,
build tags or dependencies. The scope is `active_build` and
`completeness` stays `unknown`. A missing `omitted` count only means
the tool could read the source lines it sampled.

The CLI uses Git root discovery with the working directory as a fallback.
Use `--root .` to anchor `refs` at the current directory inside a larger
checkout. MCP accepts the usual `root` argument.

For a specific directory, use `--within DIR` or `within` with any reference
format. The directory is recursive and relative to the project root.
Use `--exclude-tests` or `exclude_tests` for the same path rules as
[caller queries](#call-lines-by-file). Both filters apply before sampling.
The server still searches its active build. A null result means no data.
The CLI exits nonzero for failed names, null results or omitted lines.

Use the spelling split as a hint. Generic calls and calls split across lines
can land in `other`. Declarations echoed by a server, casts and macros can
look like calls. Inspect uncertain sites and check build coverage before
editing. The source-based formats use the editing session's view of
project files, with limits of 48 files, 120 distinct lines and two seconds
for retrieval per symbol, subject to the batch deadline. Lines over 512 bytes or with over 64 starts are skipped.
`omitted` counts skipped lines, including unreadable or stale files. Use
`occurrences` for the unabridged positions by line.

### Call lines by file

Use `incoming_calls` to see which files and lines
call a function. For example, to find calls to `Group::attach`, send

```json
{"name":"incoming_calls","arguments":{"path":"src/mux/group.rs","name":"impl Group/attach"}}
```

On this checkout, rust-analyzer reported six call lines in two files.

```json
{"src/mux/group.rs":[1105,1144,1172],"src/mux/mod.rs":[263,288,320]}
```

Each list contains sorted, distinct **one-based** start lines. Two calls on
one line share an entry. Paths use the same rules as compact references.
An empty caller list returns `{}`. Passing `"format":"full"` preserves
caller names, ranges and separate targets. Use it for ambiguous targets or
if the server supplies callers without ranges.

When a server lacks call hierarchy support, try `referencing_symbols` and
inspect candidate lines. References can include imports and non-call uses.
Both tools depend on the active build. If you expect callers behind a Rust
feature flag, check the [Cargo features](configuration.md#cargo-features)
and search the source before concluding there are none.

### Batch callers

Group up to 32 unique names by defining file. Use `names` in place of
`name` or coordinates. Each row has a one-based `declaration` line and
`calls` grouped by file, or an `error` for that name. With `summary`,
`lines` counts distinct file/line pairs and `files` counts paths. The
batch shares one outline, one deadline and one optional disk scan. Up to
two hierarchy lookups run concurrently.

When the server reports distinct start columns on one line, the batch
also returns `multiple` with the position count for that line. For
example, `{"calls":{"file.cpp":[9,11]},"multiple":{"file.cpp":{"9":2}}}`
represents three start positions across two lines. Repeated reports of
the same position count once. This reflects the server's ranges. Macro
expansions, missing columns and incomplete indexes can obscure actual
expressions. Single-name, coordinate and summary output stay line-based.

```json
{"name":"incoming_calls","arguments":{"path":"src/symbols.rs","names":["resolve_rows","selection"],"within":"src","summary":true}}
```

For compact single or batch queries, `within` restricts **callers** to a
recursive project-relative directory without parent components or symlinks.
`exclude_tests` skips directories named `test`, `tests`, `__tests__` or
`testdata` and conventional file names such as `test_*.py`, `*_test.go`,
`tests.rs`, `*.test.ts` and `*.spec.ts`. Go files use only the `_test.go`
suffix and `testdata` directory rules, so `test_service.go` remains in scope.
Inline test modules can remain.
The filters apply to the returned locations and disk check. The language
server may still index the entire workspace.

By default, a second text block reports `review.files_scanned` and flags
discrepancies. Inspect `possible` for calls the server missed and `check`
for hits such as a function passed as a callback. For example, an import
alias can produce this result.

```json
{"review":{"files_scanned":909,"possible":{"json_script":["django/template/defaultfilters.py:91 return _json_script(value, element_id)"]}}}
```

When the server found calls for a batch target, `possible` includes
source on the first two hints for that target and just `path:line` on
subsequent hints. Empty results and `check` keep the source snippets.

If the scan runs out of budget, `review.search_within` can narrow the
follow-up search. A batch that finishes scanning first-party files before
hitting a limit in `thirdparty` may report `"partial":true` with
`"search_within":["thirdparty"]`. Search those directories for gaps.
Without that field, check the entire requested scope. The usual excluded
paths and limits still apply.

The check recognizes common call syntax and some single-line `as` imports.
It can miss dynamic calls, multiline aliases or unsaved text, and can flag
examples in strings. Inspect the flagged lines and search any gaps. Use
`verify:false` when you only need the semantic result.

Shell clients can use the same read-only query without an MCP integration.

```sh
structured-tools calls src/symbols.rs resolve_rows selection --within src --summary
```

It prints a JSON object with `results` and optional `review`. Individual
errors preserve successful rows and set a nonzero exit status. Use
`--exclude-tests` or `--no-verify` as needed. The `read`, `check`, `refs` and `calls`
commands keep the broker warm for 60 seconds by default. Set
`STRUCTURED_TOOLS_KEEP_WARM_SECS=0` to disable reuse after disconnect. If rust-analyzer reports ongoing indexing, the
CLI keeps the connection open and retries that read while the configured
request timeout permits. For a large cold workspace, try
`STRUCTURED_TOOLS_TIMEOUT_SECS=90`.

### Reviewing possible omissions

`incoming_calls`, `rename_preview` and `rename_symbol` can return a second
MCP text block. Parse the primary JSON in `content[0]` independently.
An example of the second block follows.

```json
{"review":{"possible_cfg":{"src/extra.rs":[10,20]}}}
```

- On single-name or coordinate Rust calls with one target and usable ranges, `possible_cfg` lists
  call-like text absent from the returned lines near a `cfg(feature)`
  attribute or inside a module that appears feature-gated.
- For renames, including dry runs, the scan looks for the old identifier
  after projecting the validated edits onto the affected buffers. Other files
  come from disk. `remaining` lists matches outside suspected feature gates.
  Paths are relative to the project and lines are one-based.
- For a rename, `possible_comment_edits` flags up to four original
  `path:line` locations where the server edited a qualified name in a
  possible comment. For example, gopls can also change an example referring
  to a different package's method. This heuristic checks lines starting
  with `//`, `/*` or `#` after indentation. `more_comment_edits` signals
  additional hits. Inspect the diff before accepting those changes.
- A match can be an unrelated symbol, comment or string. These hints never
  add edits or change the semantic counts. An empty review can still miss uses.
  Check the build settings and review the diff.

The scan looks at files with the same extension, treating C/C++, JS/TS and
Python source/stub extensions as families. It skips symlinks, hidden
directories, `target`, `node_modules`, `vendor`, `build` and `dist`. A scan
has a three-second budget, 100,000 directory entries, 128 MiB of reads and
a 4 MiB limit per file. `partial: true` indicates incomplete scanning, for
example a read error or budget limit. `truncated: true` means there were
more than 24 matching lines. Pass `"verify":false` to skip the text check
and keep all normal edit safeguards.

## Shell commands

These are CLI entry points. They add no tools to the MCP catalog.

- `peek FILE [NAME... | --match TEXT] [--full]` reads a regular UTF-8 file
  up to 4 MiB without starting a broker. The outline shows at most 80
  declarations. Filter it by case-insensitive substring. A slash in the filter
  searches qualified paths. Named reads split 6 KiB evenly among up to
  16 declarations and mark omissions between the beginning and end.
  A trailing `--full` on a named read raises the combined limit to 4 MiB.
  A partial parse prints a warning. Ambiguous, missing or broken requests
  exit nonzero even if other bodies were available. Use `read` for the
  server's view. Syntax ranges are never edit targets.
- `rename FILE NAME NEW [--apply] [--keep-comments] [--full]` uses the MCP rename checks.
  Prefer the exact path from `read`. For Go, `Type/Method` and `Type.Method`
  can resolve an unambiguous receiver before the server rechecks the exact
  target. The default preview returns file and edit counts and up to four
  original project-relative, one-based edit sites. Use `--full` for the
  workspace edit. Applying requests a new plan against current buffers.
  Compact output samples up to four lines each for `remaining` and
  `possible_cfg`. The corresponding `_omitted` counts describe this sampling.
  The underlying scan can still be partial or truncated with `--full`.
  With gopls, `--keep-comments` validates the complete plan and removes
  replacements inside parsed Go comments. It requires whole identifier
  replacements in parseable Go files up to 4 MiB each. It refuses ambiguous
  ranges and an empty result. Check `review.skipped_comment_edits` and
  update stale documentation separately. Repeat the flag on apply.
- `verify -- COMMAND [ARG...]` directly executes the given program and
  arguments. Standard output and standard error share a pipe. The summary
  samples up to three hints on success or up to six likely error lines and
  four tail lines on failure, clipping each input line at 240 bytes. It
  preserves exit codes 0 through 255. A signal, an unrepresentable status
  or a wrapper error returns failure. A descendant holding the pipe open
  can cause an incomplete-output notice after the direct child exits.
  Exit 0 alone cannot establish that the intended tests actually ran.

## Diagnostics and code actions

| Tool | Arguments | Result |
| --- | --- | --- |
| `diagnostics` | `path`, optional `name`, `fresh`, `changed` | Diagnostics for a file or a named symbol. Uses pull diagnostics when advertised, otherwise waits for `publishDiagnostics`. |
| `code_actions` | `path`, Target, optional `end_line`, `end_character`, `diagnostics`, `only` | Available actions at a position or range. No commands are executed. Use `only` to filter by action kind. |

Both tools merge primary and auxiliary results unless you specify `server`.
Additional servers have a five-second limit each. You can pass diagnostics
back to `code_actions` unchanged. The broker uses `_server` and `_encoding`
to route and translate them, then strips those fields before forwarding.

### Position encodings

MCP inputs always use zero-based lines and **UTF-16 columns**, including
range ends. The broker converts them to each server's negotiated encoding.
Single-server results use that encoding (UTF-16 by default). Diagnostics
include `_server` and, for other encodings, `_encoding`. Merged results identify
their source with `_server` and normalize diagnostic ranges and target-file
edit ranges to UTF-16.

## Editing

**Extraction previews by default.** Rename, replacement, insertion and deletion
apply by default. For those operations, pass `"dry_run":true` for a validated
`WorkspaceEdit` without writing. You can also use `rename_preview`.

```json
{"name": "rename_symbol", "arguments": {"path": "src/main.rs", "name": "run", "new_name": "execute", "dry_run": true}}
```

| Tool | Arguments | Description |
| --- | --- | --- |
| `extract_function` | `path`, `line`, `end_line`, optional `character`, `end_character`, `preview_id` | Preview a same-file extraction, then apply by ID. |
| `rename_preview` | `path`, Target, `new_name`, optional `verify` | Return the server's proposed workspace rename without modifying files. |
| `rename_symbol` | `path`, Target, `new_name`, optional `dry_run`, `format`, `verify` | Apply a workspace rename across existing project files. |
| `replace_symbol_body` | `path`, `name`, `content`, optional `dry_run` | Replace the full symbol definition, including its signature. |
| `insert_before_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately before the symbol range (include any newlines/indentation). |
| `insert_after_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately after the symbol range (include any newlines/indentation). |
| `safe_delete_symbol` | `path`, `name`, optional `dry_run` | Require `selectionRange`, a confirmed declaration, no outside references and a clean source scan. |

An applied `rename_symbol` returns a summary such as
`{"applied":true,"via":"disk","file_count":3,"feedback":{"checked":3}}`. Pass `"format":"full"` for
the `files` array of URIs instead of the count. Both preview forms return
`documentChanges`. See [reviewing possible omissions](#reviewing-possible-omissions)
for the optional second block.

### Checking manual edits

```sh
structured-tools check src/calls.rs src/main.rs
```

When you know the affected files, supply the edited files and the callers.
The CLI groups 1–16 paths by project and refreshes the supplied dependencies
before requesting diagnostics.

For one edited file, let the language server find uses of 1–16 distinct
symbols defined there. For example, after changing a helper in a Go router,
run the following from the module root.

```sh
structured-tools check mux.go --uses mapFromPairsToString
```

`--uses` checks the definition first, then up to 15 other project files
in path order, once per file. Paths are relative to the project root.
The server can return imports, tests and values as well as calls. Unknown
symbols, failed lookups and omitted files produce a nonzero exit status.
The summary counts attempted files. A clean result covers only the files
returned in the active build. Index gaps, deleted symbols and indirect
uses can leave affected code outside the check.

Both forms report at most 12 errors and warnings per
file, errors first, with one-based lines and columns. Columns use the
server encoding for a single server and UTF-16 for merged results.
Reported errors or failed primary checks produce a nonzero exit status.
Auxiliary servers are best effort. Warnings alone succeed. Open buffers
still take precedence over disk. The broker ignores early unversioned
empty push reports that could be stale. A server sending only such a
report can time out. On startup, typescript-language-server can report
syntax before types. For fresh requests with at least two seconds available
during the server's first five seconds, the broker gives the first eligible
empty report 500 ms to be superseded. Slower semantic results can still
arrive too late.

With MCP, pass `fresh:true` for a new report on a temporarily opened file
and `changed:["lib.ts","app.ts"]` on the first `diagnostics` call after
external edits. Up to 16 paths within the project can be refreshed.
Headless servers receive file-change notifications. An idle TypeScript
server also reloads the supplied dependencies. A warm server can miss a
change to an omitted file. Diagnostics depend on project settings and
server capabilities. Run the project's tests and type checks as well.

### Automatic edit feedback

The six tools that write code compare diagnostics before and after applying
each edit. They use the same language server and prefer the editor's live
text when it owns the file. The result arrives with the edit response.
Previews, dry runs and changes made outside these tools skip the check.
Set `"feedback":false` on a write to skip feedback.
This is independent of `verify`, which controls a text search for omissions.

```json
{"applied":true,"via":"disk","files":["file:///project/app.go"],"feedback":{"checked":1,"new":["app.go:3 error undefined: broken"]}}
```

- `checked` counts files for which the server returned both reports.
  `new` lists errors, warnings and unclassified diagnostics added in those
  files. Locations use one-based lines.
- `check_callers:true` advises a build and caller review when
  `replace_symbol_body` appears to change a signature. This hint compares
  text before the first
  opening brace in C, C++, Go, Rust, JavaScript, JSX, TypeScript and TSX, or the
  first line in Python. Complex signatures and decorators can fool it.
- In that case the server also requests references before the edit and
  samples up to two other project files in canonical URI order. It drops
  aliases of the edited file and duplicate paths before sampling. The same
  time and byte limits apply. `feedback.callers` reports their own `checked`, `unchecked`,
  `new` and `current` values. This sample includes value uses. It can miss
  dynamic dispatch, inactive code and unindexed references. If the lookup
  times out or finds no other file, the warning remains without a sample.
- `unchecked` counts changed files without a comparison, including timeouts,
  outdated editor text and files over budget. If only the second report
  arrived, `current` lists findings that might predate the edit.
- Each report shows at most six findings across both lists. `omitted` counts
  additional findings. Messages longer than 180 characters are shortened.
  Run `diagnostics` for details or to include auxiliary servers.

The broker checks up to four changed files, starting with the target. It
budgets 4 MiB total using the larger of each file's two sizes. Requests run
concurrently within each phase, with about 850 ms before the write and
1.2 s after. Caller checks wait for the edited text to become visible.
An open caller on a push server needs a report published at or after
that change. A missing update leaves the caller unchecked. Missing feedback never rolls back a successful edit. If
`applied` is true, inspect the result before attempting further changes.

The comparison matches by file, severity, source, code and message. A line
shift alone does not count as a new error. Fixing an error and introducing
an identical one elsewhere in the same file can cancel out. Reports can
also arrive late or omit compiler errors. Check the diff and run relevant
builds and tests even when `new` is absent.

### Extract a function

In agent mode, load `extract_function` first. Select complete statements
using zero-based lines, including the last line. Omitted columns select
from the first non-whitespace character through the last non-whitespace
character. Explicit columns use UTF-16, with an exclusive end.

```json
{"name":"extract_function","arguments":{"path":"cart.go","line":3,"end_line":6}}
```

Inspect the returned `changes`. Each hunk has a **one-based** original
`line` and exact `before` and `after` text. To apply, repeat the same
request with the returned `preview_id` in `arguments`. The server recomputes
the action. A changed file, range or result invalidates the preview.
The ID checks freshness. The client's normal edit permissions still apply.

The language server chooses the helper name. Use `rename_symbol` if needed.
Review the diff, check diagnostics and run relevant tests. Extraction
preserves existing bugs too, so include a regression test when fixing one.

The tool requires a unique enabled function extraction with plain edits
to the selected file. It can resolve a deferred action. Commands, snippet
edits, other files and previews over 64 KiB are rejected. We exercised
headless gopls and rust-analyzer. The tested TypeScript server returned
a command, so the tool stopped without executing it. Editor capabilities
can affect which actions are available.

### How edits are applied

The broker serializes mutations and checks project containment, snapshots,
document versions and non-overlapping ranges before writing. It rejects
file creation, renaming or deletion, annotated edits and unverified versions.
For a `gopls` rename, a closed secondary `.go` file with version zero must
have a modification time no later than the query start. Every replacement
must match the original whole identifier and the exact requested new name.

- **Open files.** If any target is open, the entire edit goes to its editor
  through `workspace/applyEdit`, with versioned `documentChanges` when supported.
  Multiple owners, stale snapshots, unsupported editors or refusals stop the
  edit. There is no disk fallback. Successful edits may remain unsaved.
- **Closed files.** The broker can use a single capable editor. Otherwise it
  stages temporary files in the target directories, syncs them and replaces
  each file by atomic rename. Rollback across files is best effort.
- **Interrupted edits.** Check the editor and disk before retrying. The broker
  never retries mutations automatically.
- **Deletion.** If the language server reports no outside references,
  `safe_delete_symbol` also checks for the old name after projecting the
  deletion. It refuses to proceed on a match or an incomplete scan. This
  conservative check can block deletion because of unrelated names or
  comments. The [scan limits](#reviewing-possible-omissions) apply. Dynamic
  uses, excluded paths and other files' unsaved buffers can escape detection.
  In Go, the guard rejects package initializers and executable entry points.
  Before removing a method it also queries implementations, vetoing possible
  interface uses. This can block a method that satisfies an unused interface.

## Indexing and concurrency

Each MCP process handles calls sequentially. Separate clients can query the
same server concurrently. Overlapping requests for a closed file share a
temporary `didOpen` until the last request finishes.

On headless rust-analyzer, `symbols`, plain `read_symbol` and file-scoped
`find_symbol` can run after initialization. Semantic queries and edits wait
up to 25 seconds from startup or the start of a subsequent indexing period
reported through `experimental/serverStatus`. Repeated busy notifications
do not extend that deadline. Retry the query once indexing finishes.

See [broker lifecycle and limits](sharing.md#broker-lifecycle-and-limits)
and [environment variables](configuration.md#environment-variables) for
connection limits and timeouts.
