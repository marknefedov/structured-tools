# Language server sharing

Each editor launches its own proxy. The proxy speaks LSP over stdio and
connects to a local broker. The broker decides whether to reuse a running
language server. No editor plugin or separate daemon setup is required.

For setup, see [editor settings](editors.md) or [PATH shims](#path-shims).
If you see duplicate processes, start with [troubleshooting](#why-are-two-servers-running).

## When editors share a process

The proxy uses the first local directory in `workspaceFolders`, then `rootUri`,
then the working directory. It selects the nearest enclosing Git worktree
as the broker root, falling back to the nearest directory containing
`.structured-tools.json`, then the selected directory. It forwards the full
workspace folder list unchanged.

Within a broker, two editors can share a server if both of these match.

- The resolved executable path and its arguments, in order.
- The LSP `initialize` parameters, including workspace folders, capabilities,
  client information and initialization options. The broker normalizes
  `processId` and handles the startup `workDoneToken` separately.

Two windows of the same editor with identical settings are a good first test.
Opening the same repository in different editors can produce different
capabilities. Separate Git worktrees always have separate brokers. A monorepo
can also have several language servers under one broker.

### What happens to unsaved changes

Identical views of a file share one upstream `didOpen`. The proxy tracks each
editor's version and snapshot. Editing a file open in only one editor keeps
the shared server. Closing the last view sends `didClose`.

Suppose windows A and B have `main.rs` open. When you type in A, the broker
starts a private language server for A's entire session. It replays A's
settings and open buffers before forwarding the change. B keeps its server
and its view of `main.rs`. While the texts differ, MCP reports a conflict
for that file. Even if the texts match again, A stays private until it
disconnects. A new server may need to reindex the workspace.

Conflicting initial text, workspace folder changes and differing
`workspace/didChangeConfiguration` settings can also isolate a session.
Affected in-flight requests return `ContentModified` (`-32801`).

If the proxy cannot replay an incremental change locally, it still forwards
the change. MCP access to that buffer resumes after a full sync or reopen.

### Protocol and callbacks

The proxy supports LSP 3.17+ with `Content-Length` framing, custom methods,
full and incremental sync, and negotiated UTF-8, UTF-16 or UTF-32 positions.
Legacy `offsetEncoding` is unsupported.

- Each editor keeps its own request IDs, cancellations and progress tokens.
  The proxy translates diagnostic and edit versions for each view.
- Late joiners receive dynamic registrations. The proxy mirrors registration,
  progress creation and refresh requests, then passes one reply upstream.
- `workspace/applyEdit` goes to the originating editor or the unambiguous
  buffer owner. The proxy declines ambiguous requests.
- `window/showMessageRequest` and `window/showDocument` wait for an answer or
  disconnect. Other callbacks use an available editor with a 30-second timeout.
- The proxy forwards server stderr on a best-effort basis. Bounded queues
  isolate slow readers and disconnect persistently stalled clients.

## PATH shims

A shim is a launcher with the same name as a language server. It lets editors
that search `PATH` use the proxy without a separate setting for each language.
For extensions with a bundled server, [set the executable path directly](editors.md#vs-code-and-cursor).

1. Install your language servers with mise or your usual package manager.
2. Review the dry run before creating launchers. The last command prints
   their directory.

   ```sh
   structured-tools shim sync --dry-run
   structured-tools shim sync
   structured-tools shim dir
   ```

3. Put the printed directory **before** your language server and package
   manager directories on the editor's `PATH`.
   - **Windows** — add the directory to your user Path above the mise shims.
     The default is `%LOCALAPPDATA%\structured-tools\shims`.
   - **macOS and Linux** — use the editor's launch environment or login
     profile. The default is `~/.local/share/structured-tools/shims`.
     For a shell that already finds `structured-tools`, use
     `export PATH="$(structured-tools shim dir):$PATH"`.
4. Restart the editor. Run `structured-tools shim status` in the same
   environment to check for shadowed launchers. This reports installation
   and path order. Live sessions are visible through [MCP status](mcp.md#sessions).

### Manage launchers

| Command after `structured-tools shim` | Effect |
| --- | --- |
| `dir` | Print the managed launcher directory. |
| `status` | Inspect ownership, shadowing, PATH order and mise hints. |
| `sync --dry-run` | Preview changes. |
| `sync` | Refresh existing shims and add eligible installed servers. |
| `sync --prune` | Also remove obsolete auto-created shims. Explicit additions stay. |
| `add ruff pyright` | Add or retain specific launchers. The Pyright launcher is `pyright-langserver`. |
| `remove ruff` | Remove the managed launcher for one server. |
| `remove --all` | Remove all managed launchers. Restore explicit editor paths first. |

Run `sync` after installing a server or upgrading structured-tools, particularly
on Windows where a launcher can be a copy of the binary. Updating an underlying
server at the same path only requires restarting clients.

Auto-sync covers dedicated servers such as `gopls`, `clangd` and
`rust-analyzer`, dedicated stdio launchers and selected subcommand servers.
Use `add` for multipurpose tools such as Ruff and Biome. Generic runtimes
such as Node, Python and Java are excluded. Define custom servers in
[user configuration](configuration.md#user-example) before adding them.

Interactive uses, help and version checks, recognized non-LSP commands such
as `ruff check`, and non-stdio transports pass through to the real tool.
Set `STRUCTURED_TOOLS_PASSTHROUGH=1` for a temporary bypass. The proxy excludes
its own shim directory from discovery and child paths to prevent recursion.
It checks ownership against `.structured-tools-shims.json` using SHA-256 on
Windows and symlink targets on Unix. Unmanaged files are left alone.

### Optional mise hook

After testing `structured-tools shim sync`, you can add a `postinstall` hook
to your global mise config to refresh launchers automatically.

```toml
[hooks]
postinstall = "structured-tools shim sync"
```

Keep `--prune` out of this hook. The install can still be updating the tool
list when the hook runs. Prune manually after uninstalling servers.

## Why are two servers running?

1. **Check the process tree.** Each editor has its own proxy. Count the
   language servers the broker launches. If using MCP, inspect `sessions` and
   `warnings` in [project status](mcp.md#sessions).
2. **Check the broker.** Clients need the same canonical project root,
   structured-tools version and temporary directory. A stale copied launcher
   can start a different broker. Refresh it with `structured-tools shim sync`.
3. **Compare executable paths.** Activated shells may see a versioned
   installation while a GUI sees a mise shim. A launcher can select a tool
   at runtime or set its environment, so the broker preserves its identity.
   Pin the [mise shims directory](editors.md#mise-paths) in `extra_paths` or
   use the same absolute server path on both sides. Overlapping non-private
   sessions with different executables can trigger an editor warning.
4. **Compare arguments and initialization settings.** Check workspace folders,
   capabilities and options. A private session stays separate after a conflict.
5. **Check how the editor launches the server.** Some Unix launchers resolve
   symlinks before execution, losing the shim name. Use the explicit
   `structured-tools lsp -- SERVER` form if the editor accepts arguments.

## When an agent connects

MCP prefers a live editor session holding the file, including for custom
servers. Conflicting open buffers or ambiguous sessions produce an error.
For a closed file, the editor's command can include extra trailing arguments
after the configured server command.

If MCP starts first, a compatible editor can join the headless server.
An editor that needs richer capabilities can replace it, causing one
reindex. Retry interrupted read-only calls once the editor is ready. A
server used by MCP can stay warm after the editor closes.

For [edits](mcp.md#how-edits-are-applied), the broker checks which editor
owns the affected buffers before deciding where to send the changes.

## Broker lifecycle and limits

The broker starts on demand, reads configuration and inherits the first
client's environment. One editor's shutdown detaches only that editor.
When the last client disconnects, the broker shuts down the servers and
removes its endpoint record once any grace period expires.

After a successful project call other than `status`, a client can
keep the broker available for reuse after disconnect. The default is
120 seconds for `--agent`, 60 for the standalone `read`, `check`, `refs`
and `calls` commands, and zero for standard MCP. The latest outstanding
expiry applies. Editors and status-only connections cannot extend it.
An individual idle server can expire sooner. To pick up configuration or
environment changes, disconnect all clients and wait for expiry. For
immediate shutdown, start each client with
`STRUCTURED_TOOLS_KEEP_WARM_SECS=0`.

- **Local state.** The broker binds an ephemeral port on `127.0.0.1` and uses
  a 32-byte random value for a mutual handshake. Endpoint records and locks
  live under the OS temporary directory in `structured-tools` on Windows
  or `structured-tools-<uid>` on Unix. Use a private temp directory on
  Windows. Unix checks ownership and mode `0700`.
- **Recovery.** If a server crashes, attached editors can reinitialize with
  their live buffers. After a broker crash, the next startup reclaims stale
  unlocked state. MCP retries read-only calls once. Inspect any interrupted
  edit before retrying it.
- **Limits.** A broker accepts up to 64 concurrent clients. LSP frames are
  limited to 16 MiB. MCP tools accept files and buffers up to 4 MiB.
  See [environment variables](configuration.md#environment-variables) for
  MCP timeouts and project limits.
