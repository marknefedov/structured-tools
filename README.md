# structured-tools

`st` finds, reads, traces and renames code by symbol instead of by text. It is a command-line tool for coding agents and works from bash or any language that can run a program.

> **Work in progress.** This branch is a rewrite of version 0.3.0 with no compatibility. `docs/benchmarks.md` and `benchmarks/` still describe the old tool. It has not been shown to improve a model's results yet. See [issue #32](https://github.com/marknefedov/structured-tools/issues/32).

## Commands

```
st def Heap.Delete            where a name is declared, * works as a wildcard
st read Heap.Delete parseUrl  whole declarations by name, without line ranges
st refs Heap.Delete           every real use, plus proof that none are missing
st callers Heap.Delete        who calls it, --depth 3 for their callers too
st rename Heap.Delete=Remove Queue.pop=take --write    across all files
st check                      type errors in your edit and in its callers
```

Results go to standard output as `path:line:col:text`, the format of `rg --vimgrep`. Everything else goes to standard error. `-` reads targets from standard input, so commands combine:

```sh
rg --vimgrep 'func New' | st refs - --calls --no-tests | cut -d: -f1 | sort | uniq -c
```

`st COMMAND --help` has the details.

## What `refs` and `rename` tell you

A language server finds the uses. `st` then searches for every other place the same word appears and explains it: another symbol, a comment or string, a separate module, or something the server could not see, with the reason. Those last ones are listed with a `?` so you can look at them. `rename` does not edit them.

## Install

```sh
cargo install --git https://github.com/marknefedov/structured-tools --branch frontier-tools
```

`def` and `read` need nothing else. The other commands need the language server for the project on your `PATH`:

| Language | Server |
|---|---|
| Go | `gopls` |
| Rust | `rust-analyzer` |
| TypeScript, JavaScript | `typescript-language-server`, or `tsc` from TypeScript 7 |
| Python | `pyright-langserver` |

`st` never starts a server from inside the repository. `typescript-language-server` does load the project's own TypeScript if it is installed. About 20 more servers are found the same way, such as `clangd` and `jdtls`, but only the ones above have been tested.

To use another server or change its settings, create `~/.config/structured-tools/config.json`:

```json
{"servers": {
  "pyrefly": {"command": ["pyrefly", "lsp"], "languages": {"py": "python"}, "roots": ["pyproject.toml"]},
  "gopls": {"options": {"buildFlags": ["-tags=integration"]}},
  "jdtls": {"enabled": false}
}}
```

A new server is preferred over the built-in ones for its file types. `ST_CONFIG` names another file, and `ST_GOPLS=/path/to/gopls` replaces one program.

## How it runs

The first `refs`, `callers`, `rename` or `check` starts one background process for the repository, which keeps the language servers loaded. On Kubernetes, VS Code and rust-analyzer that first query took 12 to 55 seconds, and later ones 0.5 to 2 seconds. File changes made by other programs are picked up on every query. When another program needs the memory, it unloads the servers. It ends after 15 minutes without use, or with `st stop`. `st status` shows it.

Set `ST_TIMEOUT` (seconds, default 100) if a first query needs longer, and `ST_IDLE` to change the idle time.

## Limits

- Uses inside `macro_rules!` bodies, inactive `cfg` or build tags, and untyped values are reported, not resolved.
- `st check` covers at most 100 dependent files and prints at most 100 lines, and rust-analyzer reports fewer errors than `cargo check`. Run the project's own build and tests before you finish.

## License

MIT
