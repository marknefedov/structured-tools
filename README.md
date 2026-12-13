# structured-tools

**Share one language server—and its live index—across coding agents and editors.**

`structured-tools` is a single-binary Rust broker that sits in front of your system language servers. Run it as a stdio [MCP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) server for semantic code navigation and symbol editing (inspired by [Serena's symbol tools](https://oraios.github.io/serena/01-about/035_tools.html)), or wrap your editor's language server with its standard LSP stdio proxy—or both at once.

```text
  MCP Agent 1 ──┐                              ┌── rust-analyzer
  MCP Agent 2 ──┼──▶ structured-tools broker ──┼── typescript-language-server
  Editor / IDE ─┘    (one per project root)    └── gopls / pyright / clangd / ...
```

### Why use it?

- **One index per project, not one per agent.** Multiple MCP clients and editors share a single language server process instead of spawning duplicate analyzers and burning RAM re-indexing the same workspace.
- **Live unsaved buffers & IDE-safe edits.** When an editor connects through the LSP proxy, MCP agents query the editor's unsaved buffers and route edits through `workspace/applyEdit`—keeping undo history intact without fighting the editor on disk.
- **Zero runtime baggage.** Ships as a small native Rust binary. No IDE plugin, no Python environment, and no background daemon to install or babysit—the broker starts automatically on demand and shuts down with the last client.

---

## Install

Download a prebuilt archive from the [latest release](https://github.com/marknefedov/structured-tools/releases/latest), extract the binary, and put it on your `PATH` (or reference its absolute path in your client config):

| Platform | Archive |
| --- | --- |
| Windows x64 | [structured-tools-windows-x64.zip](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-windows-x64.zip) |
| Linux x64 | [structured-tools-linux-x64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-x64.tar.gz) |
| Linux ARM64 | [structured-tools-linux-arm64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-arm64.tar.gz) |
| macOS ARM64 | [structured-tools-macos-arm64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-macos-arm64.tar.gz) |

Verify downloads against [SHA256SUMS](https://github.com/marknefedov/structured-tools/releases/latest/download/SHA256SUMS), and check your installed binary with `structured-tools --version`.

### Build from source

Requires a recent stable Rust toolchain (Rust 2024 edition):

```sh
cargo build --release --locked
```

The binary is written to `target/release/structured-tools` (`target\release\structured-tools.exe` on Windows).

---

## Quick Start: MCP Server

Register `structured-tools` **once globally** as a stdio MCP server in Codex, Claude Code, Antigravity, or any MCP client—no `--root` flag required:

```json
{
  "mcpServers": {
    "structured-tools": {
      "command": "structured-tools"
    }
  }
}
```

- **Multi-project global routing (default):** Starting without `--root` spawns **no** background broker until a tool targets a project. One MCP instance routes lazily across multiple repositories and linked Git worktrees using:
  - Absolute `path` arguments (automatically resolving the enclosing `.git` root, MCP `roots/list` workspace, or `.structured-tools.json`),
  - An optional `"root"` argument on any tool, or
  - Client `roots/list` (including `notifications/roots/list_changed`) when using relative paths.
- **Strict single-project sandbox (`--root DIR`):** Pass `args: ["--root", "/path/to/repo"]` if you want to pin and lock an MCP server instance strictly to one project directory.
- **No manual daemon:** Each active project gets its own isolated broker started on demand; in global MCP mode, idle connections are evicted automatically (`STRUCTURED_TOOLS_IDLE_SECS`, default `600` s, and `STRUCTURED_TOOLS_MAX_PROJECTS`, default `8`), closing the broker when that agent was its last client.

### Language Server Discovery & Configuration

Configure `structured-tools` **once** as an MCP server—it automatically discovers installed language servers for polyglot projects (e.g. backend + frontend + SQL) and routes every tool call by file `path`.

#### How binaries are discovered (in order)
1. **Environment override:** `STRUCTURED_TOOLS_<SERVER>` (absolute executable path, uppercase with non-alphanumerics replaced by `_`, e.g. `STRUCTURED_TOOLS_RUST_ANALYZER`).
2. **Layered JSON config:** User global config (`STRUCTURED_TOOLS_CONFIG`, `%APPDATA%\structured-tools\config.json` on Windows, or `$XDG_CONFIG_HOME/structured-tools/config.json` / `~/.config/structured-tools/config.json` on Unix), merged with project-local `.structured-tools.json`.
3. **Repo-local binaries (opt-in only):** `node_modules/.bin`, `.venv/bin` (`.venv\Scripts` on Windows), and `venv/...` are searched **only** when `"allow_project_bins": true` is explicitly set in config.
4. **System `PATH`** (absolute entries only).
5. **Common user tool directories:** Neovim Mason, `~/.cargo/bin`, `~/go/bin`, `~/.local/bin`, and global npm/pnpm/bun/yarn bins. The broker and proxy skip IDE extension directories unless you explicitly add them to `PATH` or `extra_paths`.
6. **Live proxied editor sessions:** Any custom language server launched by an editor through `structured-tools lsp -- <server>` is automatically adopted for its open files and sibling files of the same extension—even with zero config.

#### Built-in catalog & multi-LSP support
The [built-in registry](src/registry/catalog.rs) ships with `structured-tools`. Discovery is offline. The MCP `status` tool lists enabled servers whose executables it can find. Your editor or package manager handles installation and updates.

| Language | Preferred command | Alternatives |
|---|---|---|
| Swift | `sourcekit-lsp` | |
| Elixir | [`expert --stdio`](https://github.com/expert-lsp/expert) | `elixir-ls`, `nextls --stdio` |
| Erlang | [`elp server`](https://whatsapp.github.io/erlang-language-platform/docs/get-started/cli/) | `erlang_ls --transport stdio` |
| Gleam | `gleam lsp` | |
| Zig | `zls` | |
| Go | `gopls` | |
| JavaScript and TypeScript | `vtsls --stdio` | `tsgo --lsp --stdio`, `typescript-language-server --stdio` |
| Java | `jdtls` | |
| Kotlin | `kotlin-lsp --stdio` | `intellij-server --stdio`, `kotlin-language-server` |
| C and C++ | `clangd` | |

**Native TypeScript.** [TypeScript 7](https://devblogs.microsoft.com/typescript/announcing-typescript-7-0/) ships `tsc --lsp --stdio`. Older compilers use the same executable name and lack LSP support. If your `tsc` is version 7 or newer, enable it in `config.json` to prefer it over `vtsls` for both JavaScript and TypeScript.

```json
{ "servers": { "tsc": { "enabled": true } } }
```

Inside a project with `deno.json` or `deno.jsonc`, an installed `deno lsp` takes precedence. Oxlint joins diagnostics and code actions only when an Oxlint config is present. Entries marked `enabled: false` in the registry require the same opt-in as `tsc` before selecting them by name. Some require extra setup, such as a TypeScript SDK path in `initialization_options.typescript.tsdk` for Astro.

For Kotlin, the broker prefers JetBrains' `kotlin-lsp --stdio` and also recognizes Mason's `intellij-server --stdio` under the same server name. It falls back to the community `kotlin-language-server`. To select that server explicitly, pass `"server": "kotlin-language-server"`. When configuring the editor proxy, pass the actual installed executable and its arguments, e.g. `structured-tools lsp -- kotlin-lsp --stdio`.

- **Monorepo sub-project roots:** Servers declare `root_markers` (e.g. `Cargo.toml`, `tsconfig.json`, `pyproject.toml`, `go.mod`) so `backend/` and `frontend/` initialize against their own sub-project roots inside one broker.
- **Multiple LSPs per extension:** Each server has a `role` of `"primary"` (default) or `"auxiliary"` (e.g. linters such as `ruff`, `biome`, `vscode-eslint-language-server`). Navigation and editing tools route to the highest-priority primary server, while `diagnostics` and `code_actions` automatically merge results across primary and auxiliary servers. Pass the optional `"server"` argument to any file tool to target a specific server.

#### Trust policy & bringing your own LSP

User configuration (`config.json` / `STRUCTURED_TOOLS_CONFIG`) is trusted. To prevent untrusted repositories from executing arbitrary local commands automatically, project-local `.structured-tools.json` files may customize `enabled`, `languages`/`extensions`, `role`, `priority`, and `root_markers`—while setting `command`, `initialization_options`, `allow_project_bins`, or `extra_paths` requires either user config or adding the repo path to `trusted_projects` in user config:

```json
{
  "trusted_projects": ["/path/to/trusted-repo"],
  "allow_project_bins": false,
  "extra_paths": ["/opt/lsp/bin"],
  "servers": {
    "my-sql": {
      "command": ["postgres-language-server", "lsp-proxy"],
      "extensions": ["sql"],
      "root_markers": ["postgres-language-server.jsonc"]
    },
    "ruff": {
      "command": ["ruff", "server"],
      "languages": { "py": "python", "pyi": "python" },
      "role": "auxiliary",
      "priority": 50
    },
    "rust-analyzer": {
      "initialization_options": { "cargo": { "features": "all" } }
    },
    "biome": {
      "enabled": false
    }
  }
}
```

> **Note:** The broker loads configuration and inherits environment variables when started by the first client. Disconnect all clients before changing config or environment overrides.

---

## Quick Start: LSP Stdio Proxy

You can also place `structured-tools` in front of any stdio language server in your editor configuration:

```sh
structured-tools lsp -- rust-analyzer
structured-tools lsp -- typescript-language-server --stdio
structured-tools lsp --root /work/project -- clangd --background-index
```

The proxy targets **LSP 3.17+** over standard `Content-Length`-framed stdin/stdout (forwarding custom/vendor LSP extensions and server `stderr` to attached editors) and works with any stdio language server, not just the built-in list above. Non-standard pre-3.17 extensions such as legacy `offsetEncoding` are not supported.

If `--root` is omitted, the broker directory uses the same canonical project root discovery as global MCP mode (walking up to `.git` or `.structured-tools.json` from the first local `workspaceFolders` entry, `rootUri`, or current directory) so editors opening a subfolder still share an index with global MCP agents. All workspace folders in `initialize` are forwarded unchanged to the server.

### How Multiplexing Works

- **Session matching:** Editors share a language server process when their broker root, resolved executable, arguments, and `initialize` parameters match (ignoring `processId` and `workDoneToken`; the starting editor's `initialize` `workDoneToken` is rewritten and forwarded so startup progress reaches it). Different workspace folder sets or initialization options get separate processes.
- **Shared buffers:** Identical `didOpen` views share one upstream open. The proxy maintains per-editor versions and snapshots (supporting full and incremental changes using LSP 3.17 `positionEncoding`: `utf-8`, `utf-16`, or `utf-32`). Edits to a document held by a single editor stay in the shared index; closing the last view sends `didClose`. If an incremental `didChange` cannot be replayed locally, the proxy still forwards it upstream to keep the editor uninterrupted while marking that buffer out of sync for MCP until a full-document sync or reopen restores it.
- **Automatic conflict isolation:** Opening a conflicting version of an already-open document, editing a document opened by multiple editors, changing workspace folders, or sending a differing `workspace/didChangeConfiguration` transparently forks the changing editor onto its own private server—replaying configuration and open buffers before forwarding the change. In-flight requests on the previous session receive `ContentModified` (`-32801`). The forked server stays private until disconnect.
- **Request & callback routing:** Each editor keeps independent request IDs, cancellations, and progress tokens. Dynamic capability registrations are replayed to late joiners; diagnostics and versioned edits are translated back to each editor's document versions. Registration, progress-creation, and `*/refresh` requests are mirrored across peers with one editor answering upstream; `workspace/applyEdit` is routed to the command origin or unambiguous buffer owner (and declined if ambiguous). Interactive callbacks (`window/showMessageRequest`, `window/showDocument`) stay open until answered or the editor shuts down/disconnects; other server callbacks use the first available editor with a 30-second timeout.
- **Fault isolation & stderr:** An editor's `shutdown`/`exit` detaches only that editor. A crashed upstream closes its attached clients so editors can re-initialize with their live buffers. Server `stderr` is forwarded best-effort to attached editors without blocking LSP frames, and bounded output queues absorb notification bursts before disconnecting a permanently stalled peer.

---

## Sharing an Index Between Editors and Agents

To let coding agents reuse your editor's live language server and unsaved buffers:

1. Configure your editor to launch its language server through `structured-tools lsp -- <server> [args...]`. (Language servers started directly by an IDE cannot be joined.)
2. Point your MCP agents at the same project root.
3. Call the `status` MCP tool to confirm sharing—its `sessions` array reports each server `pid`, `server` name, resolved `executable`, `root`, attached `editors` count, `open_documents`, negotiated `encoding`, and `private` flag (plus a top-level `warnings` array if duplicate sessions are detected).

### Startup Order & Selection

- **Editor first:** MCP attaches to the running editor session and queries its live buffers.
- **Agent first:** A compatible minimal editor joins the existing headless server. A richer editor with custom capabilities or initialization options replaces the headless server once (re-indexing once for the editor's capabilities; in-flight MCP calls during the handoff may need a retry).
- **Session selection:** MCP adopts live editor sessions holding the target file (even for custom LSPs not in the config) and prefers live sessions with matching arguments for closed files. Conflicting open buffers or ambiguous sessions return an error.
- **Editor disconnect:** If MCP clients are still connected when an editor exits, a server used by MCP stays warm and releases only the editor's open documents.
- **Git worktrees:** Each canonical worktree root gets its own broker and index. Pass matching `--root` paths if an editor opens a subdirectory or multi-root workspace.
- **Position encoding:** Requires LSP 3.17 `capabilities.positionEncoding` (defaulting to `utf-16`). MCP coordinate inputs (`line`/`character`, `end_line`/`end_character`) are always zero-based lines and **UTF-16** columns; the broker converts them to each server's negotiated encoding (`utf-8`, `utf-16`, or `utf-32`). Single-server LSP responses return ranges in that server's negotiated encoding (`diagnostics` also tags `"_server"`, and `"_encoding"` when non-UTF-16, so diagnostics can be safely passed to `code_actions`). When `diagnostics` or `code_actions` merges results across multiple servers, each returned item is tagged with `"_server"` and target-file ranges (diagnostic ranges and target-file code-action diagnostic/edit ranges) are normalized to **UTF-16**; passing those diagnostics back into `code_actions` routes each item to its originating server, strips `_server`/`_encoding`, and converts ranges back to the server's negotiated encoding.

### Matching Executables with Version Managers & Shims

Editors and MCP clients share a language server only when both resolve the **same executable path**. With tool/version managers such as `mise`, `rustup`, `asdf`, `volta`, or `scoop`, a GUI editor often inherits a shim directory on the user `PATH` (for example `.../mise/shims/rust-analyzer`) while an MCP agent launched from an activated shell resolves the underlying install path (`.../mise/installs/.../rust-analyzer`).

`structured-tools` intentionally does **not** try to follow or unwrap shims automatically:
- Many shims are compiled launchers (e.g. `mise-shim`) or wrapper scripts rather than filesystem symlinks, so the real target is only decided at runtime.
- Symlink shims often point to a shared dispatcher rather than the language server itself (e.g. `rust-analyzer` -> `rustup`), which would collapse unrelated tools together.
- Shims can also inject environment variables before launching the real binary, so a shim and a direct binary path are not guaranteed to behave identically.

When two non-private sessions start for the same server on overlapping workspace roots with different executables, `structured-tools` sends a `window/showMessage` warning to attached editors and reports both paths in `status` (`warnings` and each session's `executable`).

To make editors and agents resolve the same binary:
- **Pin your shim directory in user config (recommended for `mise` and similar managers):** Add `"extra_paths"` to your user `config.json` (`%APPDATA%\structured-tools\config.json` on Windows, `~/.config/structured-tools/config.json` on Unix). Both MCP discovery and `structured-tools lsp -- <server>` search `extra_paths` ahead of `PATH`, so both sides resolve the exact same shim without changing your shell profile:
  ```json
  {
    "extra_paths": ["/path/to/mise/shims"]
  }
  ```
- **Or use shims in your shell profile too:** Configure your version manager in shims mode (for example `mise activate <shell> --shims`) so shells, agents, and GUI editors all resolve the same shim directory on `PATH`. *(Note: shims mode skips `cd`-hook environment activation in interactive shells.)*
- **Or pin an individual server:** Set `STRUCTURED_TOOLS_<SERVER>` to an absolute executable path, or pass the exact same binary path in your editor's `structured-tools lsp -- <path>` configuration.

After changing `config.json` or `PATH`, disconnect all clients (or restart your editor and MCP client) so a fresh broker starts with the updated paths.

---

## MCP Tools

All responses are JSON encoded as MCP text content. Tool availability and completeness depend on the underlying language server.

### Targeting Rules

Every tool except `status` accepts an optional `root` directory, an optional `server` name (when multiple servers handle a file), and a `path` (absolute recommended, or relative to the active workspace/project root; up to 4 MiB UTF-8). `find_symbol` (in `"workspace"` scope) can omit `path` when `root`/`server` or a single workspace root identifies the target; `restart_language_server` requires either `path` or `server` (and `path` when multiple workspace instances of the same server are running).

Tools marked **Target** accept *either*:
- **`name`**: a unique symbol name or hierarchical `parent/child` path (e.g., `impl Group/attach`). Prefix with `/` to require an exact full path from the file root. Ambiguous names return an error. The broker resolves the position from the symbol's `selectionRange`, falling back to `range.start`.
- **`line` and `character`**: zero-based line and UTF-16 column.

### Session & Server

| Tool | Arguments | Description |
| --- | --- | --- |
| `status` | optional `root`, optional `path`, optional `include_available` (`bool`, default `true`) | In global mode with no arguments, lists connected `projects`, `client_roots`, and `shim_pid` without spawning brokers. With `root`/`path` (or `--root`), returns that project's `broker_pid`, active `servers`, `sessions` (including resolved `executable`), `warnings` (when present), and (unless `include_available` is `false`) `available` discovered servers. |
| `restart_language_server` | `path` or `server` (at least one required), optional `root` | Restart a headless language server selected by `path` or `server` name (pass `path` if multiple workspace instances of the same server are running). Refused while an editor is attached. |

### Symbols & Search

| Tool | Arguments | Description |
| --- | --- | --- |
| `symbols` | `path` | File symbol hierarchy and LSP ranges (`textDocument/documentSymbol`). |
| `read_symbol` | `path`, `name` | Return a symbol's metadata and exact source slice. |
| `find_symbol` | optional `root`, optional `path`, optional `server`, `query`, optional `scope` (`"workspace"` default \| `"file"`), `kinds` (1–26 or names like `"function"`/`"struct"`), `depth` (`0`–`32`), `include_body` (`bool`), `limit` (`1`–`500`) | Search workspace or file symbols, optionally filtering by kind and expanding child trees or source bodies. |

### Navigation & Inspection

| Tool | Arguments | Description |
| --- | --- | --- |
| `definition` | `path`, Target | Go to definition. |
| `type_definition` | `path`, Target | Go to type definition. |
| `implementations` | `path`, Target | Find implementations. |
| `references` | `path`, Target | Find all references, including the declaration. |
| `referencing_symbols` | `path`, Target | Find references (excluding the declaration) along with each site's innermost enclosing symbol. |
| `hover` | `path`, Target | Type signature and documentation at target. |
| `signature_help` | `path`, Target | Parameter signatures at a call site. |
| `document_highlights` | `path`, Target | File-local occurrences (read/write kinds when provided by the server). |
| `type_hierarchy` | `path`, Target, optional `direction` (`"both"` default \| `"supertypes"` \| `"subtypes"`) | Direct supertypes and/or subtypes. |
| `incoming_calls` | `path`, Target | Direct callers for each prepared call-hierarchy item. |
| `outgoing_calls` | `path`, Target | Direct callees for each prepared call-hierarchy item. |

### Diagnostics & Code Actions

| Tool | Arguments | Description |
| --- | --- | --- |
| `diagnostics` | `path`, optional `name`, optional `server` | Diagnostics for a file, or filtered to a symbol's range. Merges results across primary and auxiliary servers (5 s cap per auxiliary) unless `server` is specified, tagging `"_server"` and normalizing multi-server ranges to UTF-16. Uses pull diagnostics (`textDocument/diagnostic`) when advertised, otherwise waits for `publishDiagnostics`. |
| `code_actions` | `path`, Target, optional `end_line`, `end_character`, `diagnostics`, `only`, `server` | List available code actions at a position or range without executing them. Merges actions across primary and auxiliary servers (5 s cap per auxiliary) unless `server` is specified, tagging `"_server"` and normalizing target-file diagnostic/edit ranges to UTF-16 when merging across multiple servers. |

### Guarded Editing

All five mutating edit tools **apply changes by default** and accept `"dry_run": true` to validate and return the proposed `WorkspaceEdit` without writing.

| Tool | Arguments | Description |
| --- | --- | --- |
| `rename_preview` | `path`, Target, `new_name` | Return the server's proposed workspace rename without modifying files. |
| `rename_symbol` | `path`, Target, `new_name`, optional `dry_run` | Apply a workspace rename across existing project files. |
| `replace_symbol_body` | `path`, `name`, `content`, optional `dry_run` | Replace the full symbol definition, including its signature. |
| `insert_before_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately before the symbol range (include any newlines/indentation). |
| `insert_after_symbol` | `path`, `name`, `content`, optional `dry_run` | Insert literal `content` immediately after the symbol range (include any newlines/indentation). |
| `safe_delete_symbol` | `path`, `name`, optional `dry_run` | Delete a symbol only if it has a `selectionRange`, the server confirms the declaration, and no references exist outside its range. |

#### Example Calls

```json
// Find a symbol and its immediate children in a file
{"name": "find_symbol", "arguments": {"path": "src/mux/group.rs", "scope": "file", "query": "Group", "depth": 1}}

// Inspect callers by hierarchical symbol name
{"name": "incoming_calls", "arguments": {"path": "src/mux/group.rs", "name": "impl Group/attach"}}

// Preview a rename safely before applying
{"name": "rename_symbol", "arguments": {"path": "src/main.rs", "name": "run", "new_name": "execute", "dry_run": true}}
```

---

## How Guarded Edits Work

Every mutation is serialized inside the broker and fully validated before anything is written:

- **Pre-flight validation:** Checks project containment, source snapshot freshness, document versions, and non-overlapping encoded ranges. Resource operations (create/rename/delete files), annotated edits, and unverified document versions are rejected.
- **Open in an editor:** If any target file is open in an attached editor, the entire edit is sent through that editor's `workspace/applyEdit` (using versioned `documentChanges` when supported). Multiple owners, stale snapshots, unsupported editors, or editor refusals fail immediately without falling back to disk. Successful editor edits may leave unsaved buffers in the editor's undo stack.
- **Closed files:** Routed through a single capable editor if one is attached; otherwise staged to temporary files in each target directory, synced, and atomically renamed with best-effort rollback across files if an error occurs.
- **No blind retries:** If a broker or editor connection drops during a mutation, `structured-tools` never retries automatically—inspect file/editor state before retrying.
- **Safe delete caveat:** `safe_delete_symbol` relies on the language server's reference index and cannot detect dynamic, reflective, or unindexed usages.

---

## Broker Lifecycle, Configuration & Limits

### Environment Variables

| Variable | Effect |
| --- | --- |
| `STRUCTURED_TOOLS_<SERVER>` | Override the executable for any language server (absolute file path, e.g. `STRUCTURED_TOOLS_RUST_ANALYZER`). |
| `STRUCTURED_TOOLS_CONFIG` | Path to a global JSON config file (overrides the default OS config path). |
| `STRUCTURED_TOOLS_NO_TOOL_DIRS` | When set, disables discovery in common user tool directories. |
| `STRUCTURED_TOOLS_IDLE_SECS` | Idle timeout in seconds before global MCP mode drops an unused project broker connection (default `600`; `0` disables). Dropping the connection shuts down the broker if that agent was its last client. |
| `STRUCTURED_TOOLS_MAX_PROJECTS` | Maximum concurrently connected project brokers kept open by one global MCP client (default `8`). |
| `STRUCTURED_TOOLS_TIMEOUT_SECS` | Per-request timeout in seconds for MCP queries (`1`–`90`, default `40`). |

### Architecture & Operational Details

- **Authentication & state directory:** Each broker binds an ephemeral `127.0.0.1` port and performs a mutual 32-byte random handshake with clients. Endpoint records (`*.addr`) and OS file locks (`*.lock`) live in the OS temporary directory under `structured-tools` (Windows) or `structured-tools-<uid>` with `0700` ownership verification (Unix). Clients must share the same temp directory and binary version to share a broker.
- **Broker shutdown & idle eviction:** The broker itself has no idle timer—each MCP or LSP proxy process holds an open connection, and when the last client disconnects or crashes, the broker immediately shuts down all language servers (reaping process trees via Windows Job Objects or Unix process groups / `PR_SET_PDEATHSIG` on Linux) and removes its state files. In global MCP mode, `STRUCTURED_TOOLS_IDLE_SECS` (default `600` s; `0` disables) automatically evicts unused per-project broker connections (checked periodically and before tool calls), which closes the broker if that agent was its last client.
- **Crash recovery:** If a broker dies unexpectedly, the next startup reclaims unlocked stale state files. Live MCP clients automatically reconnect and retry read-only calls once.
- **Concurrency & indexing:** Each MCP client executes its own calls sequentially, while separate agents run concurrently against the same language server with out-of-order reply routing. For files not open in an editor, overlapping MCP queries share a temporary `didOpen` until the last in-flight request completes. On `rust-analyzer`, initial headless MCP queries wait briefly (up to 25 seconds) while `experimental/serverStatus` reports active indexing; retry if the server is still indexing.
- **Limits:** Up to 64 concurrent broker clients; 4 MiB max file/buffer size for MCP tools; 16 MiB max LSP frame size.
- **Trust boundary:** Only run `structured-tools` on trusted repositories and with a private temp directory on Windows—language servers may execute build scripts or read dependencies outside the workspace.

---

## Development

Create a `feature/<name>` branch from `master` and open a pull request back to `master`.

### Maintaining the language server registry

Edit [`src/registry/catalog.rs`](src/registry/catalog.rs) directly. The initial review covered [Mason’s LSP packages](https://github.com/mason-org/mason-registry/releases/tag/2026-12-13-sleepy-rule) ([Apache-2.0](https://github.com/mason-org/mason-registry/blob/main/LICENSE)) and [Helix’s full language server configuration](https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/languages.toml) ([MPL-2.0](https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/LICENSE)), including unbound launchers. These were one-time sources. No build, CI job or runtime process fetches or refreshes the registry.

1. Check the upstream project's current stdio command and document the source in the PR. Prefer maintained first-party servers when they work headlessly. Use direct launchers for installed servers. Leave installation recipes, shell snippets and socket bridges such as Godot's `ncat` connection to explicit user configuration.
2. Add an alphabetical `server(command, extensions, root_markers, priority)` entry. Use lowercase keys for extensions and exact `filenames`. Keep root markers literal and built-in priorities below the default user priority of 110.
3. Set `role: Role::Auxiliary` for complementary tools. Use `require_marker: true` for project-specific tools or `enabled: false` for explicit opt-ins. Test competing executables, fallback behavior and ambiguous filename matches with `cargo test --locked registry::tests`.

### Running checks

Run the full check suite locally:

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --release --locked --test multiplex --test features
```

All tests are self-contained and require **no installed language servers**—the integration binaries double as scripted language servers:

- **Unit tests (`src/`):** UTF-8/UTF-16/UTF-32 offset math, incremental buffer replay, symbol path resolution, URI encoding, LSP framing, and pre-publish edit validation.
- **Broker lifecycle (`tests/multiplex.rs`):** Concurrent multiplexing, reverse reply ordering, external file-change detection during active lookups, project containment and worktree isolation, LSP crash restart, request timeout isolation, mid-request and init-time disconnects, broker crash recovery, lock contention, and last-client shutdown (re-run against the release binary in CI).
- **MCP & LSP features (`tests/features.rs`):** Editor-first and agent-first sharing, custom editor handoff, live unsaved buffers, `workspace/applyEdit` routing, callback forwarding, conflict splitting, diagnostics (push and pull), hierarchical lookup, and guarded writes.

CI runs on Windows x64, Linux x64, Linux ARM64, and macOS ARM64 with the latest stable Rust toolchain and [mr-boxington](https://github.com/jdx/mr-boxington).

---

## Publishing a Release

1. Update `package.version` in `Cargo.toml` following [Semantic Versioning](https://semver.org/).
2. Run `cargo check` to update `Cargo.lock`, commit both files, and merge into `master`.
3. Tag the release commit on `master` as `vMAJOR.MINOR.PATCH` and push the tag:

```sh
git fetch origin master
git tag v0.1.2 origin/master
git push origin v0.1.2
```

GitHub Actions verifies that the tag matches `structured-tools --version` on every platform and publishes all four release archives along with `SHA256SUMS` once all builds and release tests pass.
