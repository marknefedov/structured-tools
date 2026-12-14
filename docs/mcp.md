# MCP tools

[Register a stdio server](editors.md#register-the-mcp-server) once per client.
Run `structured-tools` without arguments. The server returns JSON as MCP text
content. Available operations depend on the language server for the file.
The symbol tools take inspiration from [Serena](https://oraios.github.io/serena/01-about/035_tools.html).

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
- **`server`** selects one language server by name. All tools except `status`
  accept it. Otherwise [server routing](configuration.md#server-selection)
  chooses the server or servers.

All tools accept `root`. All require `path` except `status`, workspace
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
additional installed servers.

## Symbols and search

| Tool | Arguments | Result |
| --- | --- | --- |
| `symbols` | `path` | File symbol hierarchy and ranges. |
| `read_symbol` | `path`, `name`, optional `format` | Exact source text, with optional symbol metadata. |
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

### Compact symbol results

`read_symbol` and `referencing_symbols` default to `"format": "compact"`.
Both still return JSON. To keep the response shape from v0.2.0, pass
`"format": "full"` on each call that needs metadata.

`read_symbol` returns just the `source` field, preserving the symbol's exact
text. Full results also include its name, name path, kind and ranges.

```json
{"source":"fn total() -> u32 { 42 }"}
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
| `implementations` | `path`, Target | Find implementations. |
| `references` | `path`, Target | Find all references, including the declaration. |
| `referencing_symbols` | `path`, Target, optional `format` | Find references (excluding the declaration) and their enclosing symbols. See [compact symbol results](#compact-symbol-results). |
| `hover` | `path`, Target | Type signature and documentation at target. |
| `signature_help` | `path`, Target | Parameter signatures at a call site. |
| `document_highlights` | `path`, Target | File-local occurrences (read/write kinds when provided by the server). |
| `type_hierarchy` | `path`, Target, optional `direction` (`"both"` default \| `"supertypes"` \| `"subtypes"`) | Direct supertypes and/or subtypes. |
| `incoming_calls` | `path`, Target, optional `format` | Caller details by default, or [call lines by file](#call-lines-by-file). |
| `outgoing_calls` | `path`, Target | Direct callees for each prepared call-hierarchy item. |

### Call lines by file

Use `incoming_calls` with `"format":"compact"` to see which files and lines
call a function. For example, to find calls to `Group::attach`, send

```json
{"name":"incoming_calls","arguments":{"path":"src/mux/group.rs","name":"impl Group/attach","format":"compact"}}
```

On this checkout, rust-analyzer reported six call lines in two files.

```json
{"src/mux/group.rs":[1077,1116,1144],"src/mux/mod.rs":[263,288,320]}
```

Each list contains sorted, distinct **one-based** start lines. Two calls on
one line share an entry. Paths use the same rules as compact references.
An empty caller list returns `{}`. The default `"format":"full"` preserves
caller names, ranges and separate targets. Use it for ambiguous targets or
if the server supplies callers without ranges.

When a server lacks call hierarchy support, try `referencing_symbols` and
inspect candidate lines. References can include imports and non-call uses.
Both tools depend on the active build. If you expect callers behind a Rust
feature flag, check the [Cargo features](configuration.md#cargo-features)
and search the source before concluding there are none.

## Diagnostics and code actions

| Tool | Arguments | Result |
| --- | --- | --- |
| `diagnostics` | `path`, optional `name` | Diagnostics for a file or a named symbol. Uses pull diagnostics when advertised, otherwise waits for `publishDiagnostics`. |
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

**Edits apply by default.** Use `rename_preview` to inspect a rename or pass
`"dry_run": true` to any of the five editing tools to validate and return a
proposed `WorkspaceEdit` without writing.

```json
{"name": "rename_symbol", "arguments": {"path": "src/main.rs", "name": "run", "new_name": "execute", "dry_run": true}}
```

| Tool | Arguments | Description |
| --- | --- | --- |
| `rename_preview` | `path`, Target, `new_name` | Return the server's proposed workspace rename without modifying files. |
| `rename_symbol` | `path`, Target, `new_name`, optional `dry_run` | Apply a workspace rename across existing project files. |
| `replace_symbol_body` | `path`, `name`, `content`, optional `dry_run` | Replace the full symbol definition, including its signature. |
| `insert_before_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately before the symbol range (include any newlines/indentation). |
| `insert_after_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately after the symbol range (include any newlines/indentation). |
| `safe_delete_symbol` | `path`, `name`, optional `dry_run` | Delete a symbol only if it has a `selectionRange`, the server confirms the declaration, and no references exist outside its range. |

### How edits are applied

The broker serializes mutations and checks project containment, snapshots,
document versions and non-overlapping ranges before writing. It rejects
file creation, renaming or deletion, annotated edits and unverified versions.

- **Open files.** If any target is open, the entire edit goes to its editor
  through `workspace/applyEdit`, with versioned `documentChanges` when supported.
  Multiple owners, stale snapshots, unsupported editors or refusals stop the
  edit. There is no disk fallback. Successful edits may remain unsaved.
- **Closed files.** The broker can use a single capable editor. Otherwise it
  stages temporary files in the target directories, syncs them and replaces
  each file by atomic rename. Rollback across files is best effort.
- **Interrupted edits.** Check the editor and disk before retrying. The broker
  never retries mutations automatically.
- **Deletion.** `safe_delete_symbol` relies on the server's reference index.
  Dynamic, reflective or unindexed uses can escape detection.

## Indexing and concurrency

Each MCP process handles calls sequentially. Separate clients can query the
same server concurrently. Overlapping requests for a closed file share a
temporary `didOpen` until the last request finishes.

On headless rust-analyzer, `symbols`, `read_symbol` and file-scoped
`find_symbol` can run after initialization. Semantic queries and edits wait
up to 25 seconds from startup while `experimental/serverStatus` reports
indexing. Retry a read if indexing is still in progress.

See [broker lifecycle and limits](sharing.md#broker-lifecycle-and-limits)
and [environment variables](configuration.md#environment-variables) for
connection limits and timeouts.
