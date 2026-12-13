# structured-tools

A Rust broker for sharing language servers and their indexes. Run it as an [MCP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) server for code navigation and editing, or as a standard LSP stdio proxy for editors. The MCP interface draws on [Serena's symbol tools](https://oraios.github.io/serena/01-about/035_tools.html). Neither mode requires an IDE plugin, Python runtime, or a separately managed daemon.

## Install

Download a binary from the [latest release](https://github.com/marknefedov/structured-tools/releases/latest). Extract it and place it on your `PATH` or use its absolute path in your MCP configuration.

| Platform | Download |
| --- | --- |
| Windows x64 | [ZIP](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-windows-x64.zip) |
| Linux x64 | [tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-x64.tar.gz) |
| Linux ARM64 | [tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-arm64.tar.gz) |
| macOS ARM64 | [tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-macos-arm64.tar.gz) |

Each release includes [SHA-256 checksums](https://github.com/marknefedov/structured-tools/releases/latest/download/SHA256SUMS).

Build with a recent stable Rust toolchain.

```sh
cargo build --release --locked
```

## Run as an MCP server

Register the executable as a stdio MCP server in each agent. Point all agents at the same project directory. For example, a Windows client that accepts `mcpServers` JSON could use the following configuration.

```json
{
  "mcpServers": {
    "structured-tools": {
      "command": "C:/tools/structured-tools.exe",
      "args": ["--root", "C:/src/my-project"]
    }
  }
}
```

Without `--root`, the server uses the nearest enclosing Git root or falls back to the current directory. On Unix the executable is `target/release/structured-tools`. There is no need to run the broker manually.

Install the relevant language server separately. The broker looks on `PATH` and never downloads tools. Override a command with an absolute executable path in the MCP client's environment. Prefix its uppercase name with `STRUCTURED_TOOLS_` and replace hyphens with underscores. For example, set `STRUCTURED_TOOLS_RUST_ANALYZER` if the default Rust shim lacks the component. The broker inherits the first client's environment. Disconnect all clients before changing it.

| Files | Command |
| --- | --- |
| Rust | `rust-analyzer` |
| Go | `gopls` |
| Python | `pyright-langserver --stdio` |
| JavaScript, TypeScript, JSX, TSX | `typescript-language-server --stdio` |
| C and C++ | `clangd` |
| Zig | `zls` |
| Lua | `lua-language-server` |

## Run as a plain LSP proxy

Use `structured-tools` as the language server command in each editor. Pass `lsp`, the separator `--`, the real server command, and its arguments as separate arguments. The proxy uses standard Content-Length framing on stdin and stdout.

```sh
structured-tools lsp -- rust-analyzer
structured-tools lsp -- typescript-language-server --stdio
structured-tools lsp --root /work/project -- clangd --background-index
```

With no explicit `--root`, the first local workspace folder, then `rootUri`, then the current directory selects the broker directory and child working directory. All workspace folders in the editor's initialize request reach the server. Multi-root indexing requires support in the language server.

- **Sharing.** The broker keys editor processes by directory, resolved executable, arguments and initialization parameters. It replaces the editor process ID and removes the initialization progress token. The remaining parameters must match, including ordered workspace folders, capabilities, client information and initialization options. Different workspace sets use separate processes. MCP has a separate pool for saved files.
- **Unsaved text.** Matching opens of a URI share one upstream open. The proxy keeps each editor's version and a snapshot for replay, including full and incremental changes in the negotiated UTF-8, UTF-16 or UTF-32 encoding. Edits to uniquely held documents remain in the shared index and may affect other editors' cross-file results. Closing the last view closes the upstream document.
- **Conflicts.** A conflicting open, an edit to a jointly open document, or a change to shared workspace folders or settings can move the changing editor to its own server. The broker replays settings and open documents before forwarding the triggering change. Pending requests on the old session receive ContentModified. The new server has to index again. It stays private until disconnect, even after the views converge.
- **Routing.** Each editor has its own request IDs and cancellation scope. The proxy maps request progress tokens, translates diagnostics and versioned edits, and replays dynamic registrations on late joins. A server edit goes to one command origin or an unambiguous owner. Ambiguous edits are declined. Registration, progress creation and refresh requests are mirrored to peers. One editor supplies the response. Other callbacks, including workspace configuration, use the first available editor and time out after 30 seconds. Use matching editor settings for shared sessions.
- **Lifecycle.** An editor's shutdown and exit detach that editor. A failed upstream closes its attached connections so editors can initialize and send their current buffers again. A slow editor can be disconnected when its bounded output queue fills. Frames are limited to 16 MiB.

## MCP tools

Call `symbols` from two agents with the same project-relative path, then call `status` from each. Both should report the same broker PID and server PID. The server map starts empty and grows on demand. Different canonical project directories, including separate Git worktrees, get independent brokers.

Every tool except `status` takes a project-relative file `path`. A **target** is either a unique `name` or zero-based `line` and UTF-16 `character`. Names can be hierarchical, such as `Session/dispatch`. Prefix with `/` to require the full symbol path. Ambiguous names fail. The server's selection range supplies the position, falling back to the symbol start for flat results.

| Tool | Additional arguments and behavior |
|---|---|
| `status` | Project root and MCP broker and server PIDs |
| `restart_language_server` | Replaces the shared MCP server for this file's language and interrupts pending calls |
| `symbols` | File outline with LSP ranges |
| `read_symbol` | `name` returns the definition and source |
| `find_symbol` | `query`, optional `scope` of `workspace` (default) or `file`, numeric LSP `kinds`, `depth` from 0 to 32, `include_body` |
| `definition`, `type_definition`, `implementations`, `references` | Target. References include the declaration |
| `referencing_symbols` | Target. Each use and its innermost enclosing symbol, if available |
| `hover`, `signature_help`, `document_highlights` | Target. Highlight kinds depend on the server |
| `type_hierarchy` | Target and optional `direction` of `supertypes`, `subtypes`, or `both` (default) |
| `incoming_calls`, `outgoing_calls` | Target. Direct callers or callees for each prepared hierarchy item |
| `diagnostics` | Optional `name` restricts results to a symbol range. Uses pull diagnostics when advertised, otherwise waits for a publication. Silence times out |
| `code_actions` | Target, optional `end_line` and `end_character`, `diagnostics` and `only` kinds. Lists actions without executing them |
| `rename_preview`, `rename_symbol` | Target and `new_name`. Preview returns the proposed workspace edit. Rename applies it |
| `replace_symbol_body` | `name` and `content` replace the whole definition, including its signature |
| `insert_before_symbol`, `insert_after_symbol` | `name` and literal `content` at the range boundary. Supply any newlines and indentation |
| `safe_delete_symbol` | `name`. Requires a selection range and a confirmed declaration with no reported references outside the definition |

For example, call `find_symbol` with `{"path":"src/lsp.rs","scope":"file","query":"Session","depth":1}`, then `incoming_calls` with `{"path":"src/lsp.rs","name":"Session/dispatch"}` if that matches the server's outline. Results are JSON in MCP text content. Language server support and index completeness determine which operations and results are available.

### Editing saved files

**The five editing tools write by default.** Pass `"dry_run":true` for a validated preview. For example, use `{"path":"src/main.rs","name":"main","new_name":"run","dry_run":true}` with `rename_symbol`. MCP cannot see unsaved editor buffers. Save affected files before editing them through MCP. Safe deletion cannot detect unindexed or dynamic usages.

The MCP broker serializes mutations, checks the source snapshot, validates project containment and text ranges, and stages replacements before writing. Workspace rename supports text edits to existing files. Resource operations, annotated edits and unverified versions are rejected. Each file is replaced atomically with best-effort rollback across files. Concurrent external writes and crashes can still leave partial changes. A lost response to a mutation is never automatically retried.

## MCP sharing and limits

- The broker listens on loopback. A per-project file lock prevents simultaneous startup races. A random handshake and port are stored under `~/.structured-tools`. Keep that directory private. Only use trusted projects and tools. Language servers can run build scripts or access dependencies outside the root.
- Each agent processes its own MCP calls in order. Separate agents can have queries in flight concurrently, even against one server. The broker assigns fresh LSP IDs, handles server requests and routes out-of-order replies back to the caller.
- The broker reads saved UTF-8 files up to 4 MiB. Matching overlapping requests share an open document until the last reply. If it changes during an active query, retry after that query completes. Other files depend on the language server's workspace indexing and file watching.
- Slow requests are individually cancelled after 40 seconds. Set `STRUCTURED_TOOLS_TIMEOUT_SECS` to 1–90 to adjust this. A crashed server fails its outstanding requests and restarts on the next call. Rust queries wait for initial indexing when rust-analyzer reports progress. Retry if the first call reports that indexing continues.
- Each stdio client holds one connection to the project broker, including between calls. When the last client disconnects or crashes, the broker immediately starts shutting down all language servers and removes its endpoint and lock files. There is no idle timer.
- If the broker crashes, the next startup reclaims abandoned state under `~/.structured-tools` after obtaining the corresponding OS lock. Live projects keep their locks. An existing client reconnects and retries a read-only call once if the connection is lost.

## Development

Create a `feature/<name>` branch from `master` and open a pull request back to `master`. GitHub Actions uses the latest stable Rust toolchain and [mr-boxington](https://github.com/jdx/mr-boxington) for linting, tests and release builds on each platform. Feature branches and pull requests run CI only. Each successful push to `master` publishes a numbered GitHub release with all four archives.

Run the checks locally with Cargo.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --release --locked --test multiplex
```

CI runs the full suite with debug assertions and repeats the broker tests against the release binary before packaging. Each scenario uses a private temporary home, real stdio clients and a scripted language server. It needs no installed language servers. The tests synchronize on protocol messages and filesystem events to cover reverse reply order, mid-query edits, path containment, worktree isolation, crashes, stale locks and last-client shutdown. Only the cancellation scenario uses a short request timeout.

The integration tests use independent clients and a scripted language server. They exercise identical MCP IDs, reverse reply order, timeout isolation, mid-query edits, path containment, worktree isolation, client and broker crashes, stale locks and a new connection during shutdown. They also cover hierarchical lookup, diagnostics, guarded writes, editor requests in both directions, conflicting buffers and multi-root folder changes. They need no external language servers.

For a live check, launch several clients against a small Rust crate with `rust-analyzer` on their shared `PATH`. Request the same function with `read_symbol` concurrently, then compare `status` results. A Windows release smoke test with 20 clients returned the expected source to all 20 and reported a single broker PID and a single rust-analyzer PID. This checks process sharing. Actual memory use depends on the workspace and language server.
