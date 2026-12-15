# Configuration reference

`structured-tools` works without a configuration file. Use a user file for settings
that apply across projects and a project file for settings shared with a repository.
Both files contain a JSON object. Omit any field to keep its previous value.

## Which settings apply?

- **LSP proxy.** The editor supplies the server arguments and initialization
  options. A bare executable name uses [binary discovery](#binary-discovery).
  A path such as `structured-tools lsp -- /opt/bin/clangd` selects the executable
  directly. Never use a structured-tools shim as the target of `lsp --`.
- **Managed shims.** The [shim commands](sharing.md#manage-launchers) read user
  settings before a project is known. A custom launcher must be defined in
  the user file with a bare executable name. At launch, the proxy can resolve
  the server in the selected workspace.
- **MCP.** The broker uses file mappings, priorities and workspace markers
  to select servers. When it starts a server itself, it supplies the configured
  command and initialization options.

## File locations and precedence

The broker starts with the [built-in server catalog](../src/registry/catalog.rs),
then reads one user file, then `.structured-tools.json` in the broker's project root.
Missing files are skipped. A nonempty `STRUCTURED_TOOLS_CONFIG` selects the user
file in place of the platform default.

| Platform | Default user file |
| --- | --- |
| Windows | `%APPDATA%\structured-tools\config.json`, falling back to `%USERPROFILE%\.config\structured-tools\config.json` if absent |
| Linux and macOS | `$XDG_CONFIG_HOME/structured-tools/config.json` when `XDG_CONFIG_HOME` is absolute, otherwise `~/.config/structured-tools/config.json` |

Disconnect all clients after editing either file and wait for the [broker grace
period](sharing.md#broker-lifecycle-and-limits) to expire. The next connection starts
a fresh broker with the new settings. To inspect discovery through MCP,
call [`status`](mcp.md#sessions) with a file path.

## Binary discovery

The [catalog](../src/registry/catalog.rs) lists known servers. Discovery works
offline. When MCP starts a language server, it checks these locations in order.

1. An executable override such as `STRUCTURED_TOOLS_RUST_ANALYZER`. Use an
   absolute path. Uppercase the server name and replace punctuation with `_`.
2. An explicit executable path in the effective `command`, if present.
3. Directories in `extra_paths`, in order.
4. Project-local directories such as `node_modules/.bin`, `.venv/bin` or
   `venv/bin` (Windows uses `Scripts` for virtual environments), only when
   `allow_project_bins` is enabled.
5. Absolute entries on `PATH`.
6. Common tool directories, including mise shims, Mason, Cargo, Go and
   global JavaScript package manager bins.

The proxy and shims also search these directories for bare executable names.
A matching explicit configured launcher path takes precedence for those
clients. The broker excludes its own shim directory to avoid recursion.
See [mise paths](editors.md#mise-paths) if different clients resolve different
copies of the same server.

## User example

This example adds a directory to executable discovery, changes Rust Analyzer's
startup options, and registers a SQL server. Replace the directory and command
with values for your machine. On Windows, use forward slashes or escape each
backslash in JSON strings.

```json
{
  "extra_paths": ["/opt/lsp/bin"],
  "servers": {
    "rust-analyzer": {
      "initialization_options": { "cargo": { "features": [] } }
    },
    "my-sql": {
      "command": ["postgres-language-server", "lsp-proxy"],
      "extensions": ["sql", "psql"],
      "language_id": "sql",
      "root_markers": ["postgres-language-server.jsonc"],
      "require_marker": true
    }
  }
}
```

### Cargo features

rust-analyzer can miss calls in modules excluded by the current build.
For headless MCP, set `cargo.features` in the rust-analyzer entry above.
Choose the features for the project you are inspecting. For example, the
[Bevy benchmark](benchmarks.md) used the following initialization options.

```json
{
  "cargo": {
    "features": [
      "bevy_dev_tools/bevy_ci_testing",
      "bevy_dev_tools/screenrecording",
      "bevy_pbr/meshlet",
      "bevy_anti_alias/dlss"
    ]
  }
}
```

Use a project-specific user config via `STRUCTURED_TOOLS_CONFIG` to avoid
applying these names to unrelated workspaces. Reconnect all clients to
reload it. If an editor starts the server, configure the features there.
The [rust-analyzer setting](https://rust-analyzer.github.io/book/configuration.html#rust-analyzercargofeatures)
also accepts `"all"`. Some features conflict. In the tested Bevy revision,
enabling `force_disable_dlss` alongside `dlss` excludes the DLSS module.

## Top-level fields

| Field | Type | Default | Behavior |
| --- | --- | --- | --- |
| `servers` | object | Built-in catalog | Maps server names or known aliases to [server settings](#server-settings). Each entry updates only the fields supplied. |
| `extra_paths` | string array | `[]` | Appends executable directories in order, user entries first. Relative entries resolve against the containing config file's directory. Searched before project binaries and `PATH`. |
| `allow_project_bins` | boolean | `false` | Enables discovery in project directories such as `node_modules/.bin`, `.venv/bin` and `venv/bin` (`Scripts` on Windows). |
| `trusted_projects` | string array | `[]` | List exact project root paths in the user file. Use absolute paths. Trust does not extend to nested projects with their own broker root. |

## Project example and trust

This `.structured-tools.json` disables Biome and limits Ruff to projects with
a Python configuration file. It works without granting the repository trust.

```json
{
  "servers": {
    "biome": { "enabled": false },
    "ruff": {
      "root_markers": ["pyproject.toml", "ruff.toml", ".ruff.toml"],
      "require_marker": true
    }
  }
}
```

An untrusted project can change routing and disable project binaries. The loader
rejects `command`, `initialization_options`, `extra_paths`, `trusted_projects`, and
`allow_project_bins: true` in an untrusted file.

To let a repository choose executables and server startup options, review its
configuration and add its root to your **user** file. The example below trusts
one project on Windows.

```json
{
  "trusted_projects": ["A:/src/my-project"]
}
```

## Server selection

Several servers can handle the same extension. Navigation and edits normally
use the highest-priority primary server. Diagnostics and code actions also
consult auxiliary servers such as linters. Pass `server` to select one by name.

The following user settings collect Ruff diagnostics alongside a Python
language server.

```json
{
  "servers": {
    "ruff": {
      "command": ["ruff", "server"],
      "languages": { "py": "python", "pyi": "python" },
      "role": "auxiliary",
      "priority": 50
    }
  }
}
```

## Server settings

Defaults below apply to **new** servers. Existing servers retain their catalog
or user settings unless overridden. String array entries must be nonempty.

| Field | Type | New server default | Behavior |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Set to `false` to disable discovery for this server. |
| `command` | string array | Required when enabled | Executable followed by separate arguments. Replaces the entire command and clears any built-in fallback executable. |
| `languages` | object | `{}` | Maps extensions to LSP language IDs, e.g. `{"py":"python","pyi":"python"}`. Replaces all previous mappings and clears built-in filename matches. |
| `extensions` | string array | `[]` | Adds or overwrites mappings after `languages` is applied. Existing mappings for other extensions remain. |
| `language_id` | nonempty string | Each extension itself | Sets one LSP language ID for the `extensions` in this entry only. |
| `root_markers` | string array | `[]` | Replaces the list of file or directory names used to locate the server workspace. |
| `require_marker` | boolean | `false` | Skip the server if no marker matches. Requires a nonempty effective `root_markers` list. |
| `role` | string | `"primary"` | Choose `"primary"` for navigation and edits or `"auxiliary"` for additional diagnostics and code actions. |
| `priority` | signed 32-bit integer | `110` | Higher values win within a role. Ties are resolved by server name in ascending order. |
| `initialization_options` | JSON value | Server default | Replaces the entire LSP `initializationOptions` value. Use `null` to clear it. |

For headless `typescript-language-server`, the default is
`{"tsserver":{"useSyntaxServer":"never"}}`. This queues semantic queries
behind project loading. With automatic routing a cold reference request
can return only the open file's matches. Preserve that option if you
replace the initialization object. For headless Pyright the broker
advertises a fixed workspace so older versions can finish initialization.
Both settings leave editor-provided initialization requests intact.

Extension keys lose leading dots and are lowercased (ASCII). For example,
`".PSQL"` and `"psql"` match the same files. Give a new server at least one
mapping so it can be selected automatically.

### Workspace selection

The broker searches from the file's directory up to the project root. It prefers
the nearest matching workspace marker (`go.work`, `pnpm-workspace.yaml`,
`settings.gradle`, `settings.gradle.kts`, `global.json`, or a workspace
`Cargo.toml`) among the configured markers. Otherwise it uses the nearest
ordinary marker. With no match it falls back to the project root unless
`require_marker` is enabled.

## Environment variables

Set these in the environment of the process that launches structured-tools.
The first client to start a broker supplies its environment.

| Variable | Effect |
| --- | --- |
| `STRUCTURED_TOOLS_<SERVER>` | Override the executable for any language server (absolute file path, e.g. `STRUCTURED_TOOLS_RUST_ANALYZER`). |
| `STRUCTURED_TOOLS_CONFIG` | Path to a global JSON config file (overrides the default OS config path). |
| `STRUCTURED_TOOLS_SHIM_DIR` | Override the PATH shim directory with an absolute path. Defaults to `%LOCALAPPDATA%\structured-tools\shims` on Windows or `$XDG_DATA_HOME/structured-tools/shims` / `~/.local/share/structured-tools/shims` on Unix. |
| `STRUCTURED_TOOLS_PASSTHROUGH` | When set to a nonempty value other than `0`, `false` or `no`, bypasses shim multiplexing and forwards directly to the real executable. |
| `STRUCTURED_TOOLS_NO_TOOL_DIRS` | When set, disables discovery in common user tool directories. |
| `STRUCTURED_TOOLS_IDLE_SECS` | Idle timeout in seconds before the MCP client drops an unused project broker connection (default `600`). Set to `0` to disable idle eviction. |
| `STRUCTURED_TOOLS_KEEP_WARM_SECS` | Per-client broker reuse after disconnect, capped at `3600` seconds. Defaults to `120` for `--agent`, `60` for `read`, `check`, `refs` and `calls`, and `0` for standard MCP. Set to `0` for no grace period. |
| `STRUCTURED_TOOLS_LSP_IDLE_SECS` | Idle timeout for individual headless language servers inside the broker (default `600` seconds). |
| `STRUCTURED_TOOLS_MAX_PROJECTS` | Maximum project connections per MCP client (default `8`, minimum `1`). The least recently used connection is evicted first. |
| `STRUCTURED_TOOLS_TIMEOUT_SECS` | Per-request timeout in seconds for MCP queries (`1`–`90`, default `40`). |
