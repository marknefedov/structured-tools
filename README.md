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

Each release includes [SHA-256 checksums](https://github.com/marknefedov/structured-tools/releases/latest/download/SHA256SUMS). Run `structured-tools --version` to check the installed version.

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

- **Sharing.** The broker keys editor processes by directory, resolved executable, arguments and initialization parameters. It replaces the editor process ID and removes the initialization progress token. The remaining parameters must match, including ordered workspace folders, capabilities, client information and initialization options. Different workspace sets use separate processes. MCP agents use the same broker and can join an editor's language server.
- **Unsaved text.** Matching opens of a URI share one upstream open. The proxy keeps each editor's version and a snapshot for replay, including full and incremental changes in the negotiated UTF-8, UTF-16 or UTF-32 encoding. Edits to uniquely held documents remain in the shared index and may affect other editors' cross-file results. Closing the last view closes the upstream document.
- **Conflicts.** A conflicting open, an edit to a jointly open document, or a change to shared workspace folders or settings can move the changing editor to its own server. The broker replays settings and open documents before forwarding the triggering change. Pending requests on the old session receive ContentModified. The new server has to index again. It stays private until disconnect, even after the views converge.
- **Routing.** Each editor has its own request IDs and cancellation scope. The proxy maps request progress tokens, translates diagnostics and versioned edits, and replays dynamic registrations on late joins. A server edit goes to one command origin or an unambiguous owner. Ambiguous edits are declined. Registration, progress creation and refresh requests are mirrored to peers. One editor supplies the response. Other callbacks, including workspace configuration, use the first available editor and time out after 30 seconds. Use matching editor settings for shared sessions.
- **Lifecycle.** An editor's shutdown and exit detach that editor. A failed upstream closes its attached connections so editors can initialize and send their current buffers again. A slow editor can be disconnected when its bounded output queue fills. Frames are limited to 16 MiB.

## Share an index between agents and editors

Launch the editor through the LSP proxy and point MCP at the same project directory. A language server launched directly by an IDE cannot be joined. Call `status` before and after the first MCP query. The `sessions` array shows each PID, number of editors, number of open documents and negotiated encoding.

- If the editor starts first, MCP uses its running server and live buffers. If MCP starts first, a compatible editor joins the running server. An editor that needs different initialization settings or arguments can replace the headless process once, which rebuilds the index. In-flight requests on a replaced process may need a retry.
- MCP selects the server holding the requested file, using the same resolved executable. For closed files it prefers a live session and matching arguments. Conflicting open views or equally suitable sessions return an error. When the editor disconnects, a server used by MCP stays warm for the remaining clients and releases the editor's open documents.
- **Git worktrees** share the broker only within the same canonical worktree root. Separate worktrees get separate indexes even when their Git metadata is shared. Automatic root discovery recognizes both the main checkout's `.git` directory and a linked worktree's `.git` file. Use the same `--root` on both clients when the editor opens a subdirectory or a multi-root workspace.
- MCP inputs use UTF-16 columns. The broker converts them to the session encoding for requests. Returned LSP ranges use the session's negotiated encoding.

## MCP tools

Every tool except `status` takes a project-relative file `path`. A **target** is either a unique `name` or zero-based `line` and UTF-16 `character`. Names can be hierarchical, such as `Session/dispatch`. Prefix with `/` to require the full symbol path. Ambiguous names fail. The server's selection range supplies the position, falling back to the symbol start for flat results.

| Tool | Additional arguments and behavior |
|---|---|
| `status` | Project root, broker and server PIDs, and session details |
| `restart_language_server` | Restarts the server for this file's language. Refused while an editor is attached |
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

For example, call `find_symbol` with `{"path":"src/mux/group.rs","scope":"file","query":"Group","depth":1}`, then `incoming_calls` with `{"path":"src/mux/group.rs","name":"impl Group/attach"}` if that matches the server's outline. Results are JSON in MCP text content. Language server support and index completeness determine which operations and results are available.

### Editing through an IDE or on disk

**The five editing tools write by default.** Pass `"dry_run":true` for a validated preview. For example, use `{"path":"src/main.rs","name":"main","new_name":"run","dry_run":true}` with `rename_symbol`. Safe deletion cannot detect unindexed or dynamic usages.

When an editor owns a target buffer, the entire edit goes through that editor's `workspace/applyEdit` request. The broker includes the editor's document versions when the client supports versioned edits. Multiple owners, unsupported edits, stale snapshots and editor refusals fail without a disk fallback. Success via the editor can leave unsaved changes in its undo history. If the editor times out or disconnects during a write, check the outcome before retrying.

For closed files, a single capable editor can accept the edit. Otherwise the broker writes directly to disk.

The broker serializes mutations and validates the source snapshot, project containment and text ranges. It stages disk replacements before writing. Workspace rename supports text edits to existing files. Resource operations, annotated edits and unverified versions are rejected. Each file is replaced atomically with best-effort rollback across files. Concurrent external writes and crashes can still leave partial changes. A lost response to a mutation is never automatically retried.

## MCP sharing and limits

- The broker listens on loopback. A per-project file lock prevents simultaneous startup races. The broker stores its port, random handshake and locks in the OS temporary directory, under `structured-tools` on Windows or `structured-tools-<uid>` on Unix. Use a private temp directory on Windows. Clients must use the same temp directory to share a broker. Only use trusted projects and tools. Language servers can run build scripts or access dependencies outside the root.
- Each agent processes its own MCP calls in order. Separate agents can have queries in flight concurrently, even against one server. The broker assigns fresh LSP IDs, handles server requests and routes out-of-order replies back to the caller.
- MCP addresses existing UTF-8 project files up to 4 MiB. The broker uses the editor's unsaved snapshot when open, with the same size limit. Otherwise overlapping requests share a temporary open until the last reply. Retry a query if the editor changed state while it ran. Other files depend on the language server's workspace indexing and file watching.
- Slow requests are individually cancelled after 40 seconds. Set `STRUCTURED_TOOLS_TIMEOUT_SECS` to 1–90 to adjust this. A crashed server fails its outstanding requests and restarts on the next call. Rust queries wait for initial indexing when rust-analyzer reports progress. Retry if the first call reports that indexing continues.
- Each stdio client holds one connection to the project broker, including between calls. When the last client disconnects or crashes, the broker immediately starts shutting down all language servers and removes its endpoint and lock files. There is no idle timer.
- If the broker crashes, the next startup reclaims abandoned state in the temporary directory after obtaining the corresponding OS lock. Live projects keep their locks. An existing client reconnects and retries a read-only call once if the connection is lost.

## Development

Create a `feature/<name>` branch from `master` and open a pull request back to `master`. GitHub Actions uses the latest stable Rust toolchain and [mr-boxington](https://github.com/jdx/mr-boxington) for linting, tests and release builds on each platform. Branch pushes and pull requests run CI only.

Run the checks locally with Cargo.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --release --locked --test multiplex
```

CI runs the full suite with debug assertions and repeats the broker tests against the release binary before packaging. Each scenario uses a private temporary home, real stdio clients and a scripted language server. It needs no installed language servers. The tests synchronize on protocol messages and filesystem events to cover reverse reply order, mid-query edits, path containment, worktree isolation, crashes, stale locks and last-client shutdown. Only the cancellation scenario uses a short request timeout.

The mixed-client suite covers hierarchical lookup, diagnostics, guarded writes, both client startup orders, editor-mediated changes, stale lookups, requests in both directions, conflicting buffers and multi-root folder changes.

For a live check, launch several clients against a small Rust crate with `rust-analyzer` on their shared `PATH`. Request the same function with `read_symbol` concurrently, then compare `status` results. A Windows release smoke test with 20 clients returned the expected source to all 20 and reported a single broker PID and a single rust-analyzer PID. This checks process sharing. Actual memory use depends on the workspace and language server.

## Publishing a release

Set `package.version` in `Cargo.toml` according to [Semantic Versioning](https://semver.org/). Run `cargo check` to refresh `Cargo.lock` and commit both files. The CLI and MCP server report this same version.

After merging, tag the release commit on `master` with `vMAJOR.MINOR.PATCH`. For example, to release version `0.1.2` from the tip of `master`, run

```sh
git fetch origin master
git tag v0.1.2 origin/master
git push origin v0.1.2
```

CI checks the tag against each binary's version and publishes the four archives and `SHA256SUMS` only after all platforms pass. Use a new version for each release.
