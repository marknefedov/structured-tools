# structured-tools

A small Rust [MCP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) server for code navigation, inspired by [Serena's symbol tools](https://oraios.github.io/serena/01-about/035_tools.html). Each agent runs a stdio client. Clients working in the same project share language servers, including their indexes. No IDE, Python runtime, language server installer, or separate service setup is required by the broker.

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

## Run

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

## Use

Call `symbols` from two agents with the same project-relative path, then call `status` from each. Both should report the same `broker_pid` and server PID. The server map starts empty and grows on demand. Different canonical project directories, including separate Git worktrees, get independent brokers.

| Tool | Arguments | Result |
| --- | --- | --- |
| `symbols` | `path` | File outline with symbol ranges |
| `read_symbol` | `path`, `name` | Source of a unique, exactly named symbol |
| `find_symbol` | `path`, `query` | Workspace matches from the language server selected by the file |
| `definition`, `implementations`, `references` | `path`, `line`, `character` | Locations, including the declaration for references |
| `hover` | `path`, `line`, `character` | Types and documentation |
| `rename_preview` | `path`, `line`, `character`, `new_name` | Proposed workspace edits, never applied |
| `status` | None | Project root and process IDs |

Positions use zero-based lines and UTF-16 columns. For example, pass `{"path":"src/main.rs","name":"main"}` to `read_symbol`. Tool results are JSON in MCP text content. Navigation results retain LSP ranges and file URIs. Support for individual operations depends on the installed server.

## Sharing and limits

- The broker listens on loopback. A per-project file lock prevents simultaneous startup races. A random handshake and port are stored under `~/.structured-tools`. Keep that directory private. Only use trusted projects and tools. Language servers can run build scripts or access dependencies outside the root.
- Each agent processes its own MCP calls in order. Separate agents can have queries in flight concurrently, even against one server. The broker assigns fresh LSP IDs, handles server requests and routes out-of-order replies back to the caller.
- The broker reads saved UTF-8 files up to 4 MiB. Matching overlapping requests share an open document until the last reply. If it changes during an active query, retry after that query completes. There are no private unsaved editor buffers. Other files depend on the language server's workspace indexing and file watching.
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

For a live check, launch several clients against a small Rust crate with `rust-analyzer` on their shared `PATH`. Request the same function with `read_symbol` concurrently, then compare `status` results. A Windows release smoke test with 20 clients returned the expected source to all 20 and reported a single broker PID and a single rust-analyzer PID. This checks process sharing. Actual memory use depends on the workspace and language server.
