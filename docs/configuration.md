# Configuration reference

`structured-tools` works without a configuration file. Use a user file for settings
that apply across projects and a project file for settings shared with a repository.
Both files contain a JSON object. Omit any field to keep its previous value.

## File locations and precedence

The broker starts with the [built-in server catalog](../src/registry/catalog.rs),
then reads one user file, then `.structured-tools.json` in the broker's project root.
Missing files are skipped. A nonempty `STRUCTURED_TOOLS_CONFIG` selects the user
file in place of the platform default.

| Platform | Default user file |
| --- | --- |
| Windows | `%APPDATA%\structured-tools\config.json`, falling back to `%USERPROFILE%\.config\structured-tools\config.json` if absent |
| Linux and macOS | `$XDG_CONFIG_HOME/structured-tools/config.json` when `XDG_CONFIG_HOME` is absolute, otherwise `~/.config/structured-tools/config.json` |

After editing either file, disconnect all clients so the next connection starts
a fresh broker. Use the MCP `status` tool with a file `path` to check discovery.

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
      "initialization_options": { "cargo": { "features": "all" } }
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

Declare custom servers in the user file if you use shims. The shim classifier
reads the built-in catalog and user settings before it knows the project root.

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
configuration and add its root to your **user** file. For example, on Windows:

```json
{
  "trusted_projects": ["A:/src/my-project"]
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
| `initialization_options` | JSON value | `null` | Replaces the entire LSP `initializationOptions` value. Use `null` to clear it. |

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

See [binary discovery](../README.md#how-binaries-are-discovered-in-order) for
executable overrides and search order.

## Catalog sources

The project maintains its own offline catalog. Initial server metadata was
adapted from [Helix](https://github.com/helix-editor/helix/blob/ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4/languages.toml)
and [Mason](https://github.com/mason-org/mason-registry/releases/tag/2026-12-13-sleepy-rule).
