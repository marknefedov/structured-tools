# Share language servers across editors and agents

[Install structured-tools with mise](../README.md#with-mise) on the machine
where your language servers run. You can use either interface independently
or combine them in the same project.

- **[LSP multiplexing](#share-a-language-server-across-editors)** lets compatible
  editor sessions share one language server process and index. No agent or MCP
  setup is required.
- **[MCP tools](#register-the-mcp-server)** let coding agents navigate and edit
  code without an editor. Connect your editor through LSP too, and agents can
  query unsaved buffers and send edits through the editor.

## Share a language server across editors

Configure each editor to launch its stdio language server through the proxy.
If your editor finds servers on `PATH`, you can use [PATH shims](sharing.md#path-shims)
instead of changing editor settings. The examples below use Rust. Install
the standalone server if needed and check its version.

```sh
mise use -g rust-analyzer
mise exec -- rust-analyzer --version
```

Choose [VS Code or Cursor](#vs-code-and-cursor) or [Zed](#zed). If your
desktop app can't find a command, check [mise paths](#mise-paths).

### VS Code and Cursor

The [rust-analyzer extension](https://rust-analyzer.github.io/book/vs_code.html)
normally uses a bundled server. With a [build that supports shims](../README.md#with-mise),
create a launcher for Rust and print its directory.

```sh
mise exec -- structured-tools shim add rust-analyzer
mise exec -- structured-tools shim dir
```

In the editor's user settings, set `rust-analyzer.server.path` to the file in
the **structured-tools** directory printed above. This setting takes a single
executable path. On macOS/Linux, omit `.exe`. No global `PATH` change is needed.

```json
{
  "rust-analyzer.server.path": "C:/Users/you/AppData/Local/structured-tools/shims/rust-analyzer.exe"
}
```

Run `mise exec -- structured-tools shim sync` after upgrading to refresh
existing launchers. To undo the change, restore the previous editor setting
before running `mise exec -- structured-tools shim remove rust-analyzer`.

### Zed

Zed has separate settings for the editor and its agent. Merge only the entries
you need into your user settings.

- [`lsp`](https://zed.dev/docs/configuring-languages) launches rust-analyzer through
  the proxy for editor multiplexing. This works without managed shims.
- [`context_servers`](https://zed.dev/docs/ai/mcp) is optional. Include it to give
  Zed's agent access to the MCP tools.

If you edit in Zed and run your agent in [T3 Code](#t3-code), only the `lsp`
entry is needed in Zed. Register MCP in T3 Code.

```json
{
  "lsp": {
    "rust-analyzer": {
      "binary": {
        "path": "structured-tools",
        "arguments": ["lsp", "--", "rust-analyzer"]
      }
    }
  },
  "context_servers": {
    "structured-tools": { "command": "structured-tools", "args": [] }
  }
}
```

If you use an absolute path for `structured-tools`, use it for both `command`
and `binary.path`. For another stdio language server, add its entry under
`lsp` and put its executable and any required arguments after `"--"`.

### Verify editor sharing

Open the same project in two windows of the same editor with identical
settings. Open a Rust file in each and try Go to Definition in both.
In a process viewer, check that the broker still has one rust-analyzer
process for the project after the second window connects. Count the
underlying server separately from the per-window proxy launchers.
If two servers start, check [what must match](sharing.md#when-editors-share-a-process)
and [when edits split a session](sharing.md#what-happens-to-unsaved-changes).

## Register the MCP server

Register `structured-tools` as a stdio server with no arguments in each
agent client you use. For Zed's agent, see [`context_servers` above](#zed).
If your client can't find the command, use the [absolute shim path](#mise-paths).

### T3 Code

In **Settings → Tools**, add a command server named `structured-tools` with
command `structured-tools` and no arguments. Start a new agent session.
Alternatively, [open a setup prompt in T3 Code](https://app.t3.codes/new?prompt=Verify%20that%20structured-tools%20is%20installed%20on%20this%20environment.%20If%20installed%2C%20register%20it%20as%20an%20environment-wide%20stdio%20MCP%20server%20named%20structured-tools%20with%20command%20structured-tools%20and%20no%20arguments.).
Review and send the draft to let the agent register the server.
See [T3 Code's supported providers and project overrides](https://t3.codes/docs/tools).

### VS Code

From Bash, you can register the server in your user profile with `code --add-mcp`.

```sh
code --add-mcp '{"name":"structured-tools","type":"stdio","command":"structured-tools"}'
```

Alternatively, run **MCP: Open User Configuration** from the Command Palette
or use `.vscode/mcp.json` for one workspace. [VS Code uses `servers`](https://code.visualstudio.com/docs/agents/reference/mcp-configuration).

```json
{
  "servers": {
    "structured-tools": { "type": "stdio", "command": "structured-tools" }
  }
}
```

### Cursor

Use [Cursor's MCP configuration](https://cursor.com/docs/mcp) in
`~/.cursor/mcp.json` for all projects or `.cursor/mcp.json` for one project.

```json
{
  "mcpServers": {
    "structured-tools": { "command": "structured-tools" }
  }
}
```

### Verify agent access to unsaved buffers

Restart the editor and agent after configuration changes. Open a Rust file
in the same Git worktree. Add `fn unsaved_example() {}` without saving and
wait for rust-analyzer to finish loading. Then try this request in your agent.

> Use structured-tools to run `symbols` and then `status` with the absolute path
> of the open file. Report the function names and attached editor count.

Look for `unsaved_example` and a rust-analyzer session with `editors` greater
than zero. Undo the test change. If the sessions are separate, compare their
[`executable` paths](sharing.md#why-are-two-servers-running)
and check that both clients use the same structured-tools version. On older
`build-*` releases, start both clients in the project root, use a relative
file path for `symbols` and call `status` without arguments.

## Mise paths

Run `mise doctor` to find the mise `shims` directory. The correct path for
each setting depends on which executable your editor needs to launch.

| What you need | Where to find it |
| --- | --- |
| The `structured-tools` command for MCP or Zed's `binary.path` | **mise** shims directory from `mise doctor` |
| The `rust-analyzer` launcher for VS Code or Cursor | **structured-tools** shims directory from `mise exec -- structured-tools shim dir` |

Use the full path to the executable, including `.exe` on Windows. The mise
shim path survives upgrades. Run `mise reshim` if a mise shim is missing.

If shells and GUI apps find different servers, put the **mise** shims
directory in [your user config](configuration.md#user-example). Replace
the example path with the one from `mise doctor`.

```json
{
  "extra_paths": ["C:/Users/you/AppData/Local/mise/shims"]
}
```

### Windows and rust-analyzer

If `mise which rust-analyzer` selects rustup's proxy while a standalone
rust-analyzer is installed, list `rust-analyzer` before `rust` in your mise
config. Keep your existing versions and options when reordering the entries.

```toml
[tools]
rust-analyzer = "latest"
rust = "latest"
```

Check `mise exec -- rust-analyzer --version` again. See
[jdx/mise#16738](https://github.com/jdx/mise/issues/16738) for details.
