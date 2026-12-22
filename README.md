# structured-tools

`st` finds, reads, traces and renames code by symbol instead of by text. It is a command-line tool for coding agents and works from bash or any language that can run a program.

**It has no proven benefit for a frontier model yet.** On six new tasks in unfamiliar projects, Claude Opus 5.6 used 5.9% fewer tokens with `st` listed than without, which can still be chance (p = 0.061). It was correct in 11 of 12 runs against 12 of 12, and used `st` in only 5 of 12. In an earlier round, on tasks that also informed the development of `st`, it used 15.7% fewer tokens (p = 0.015). [Results and limits](docs/benchmarks.md).

> **Work in progress.** This branch is a rewrite of version 0.3.0 with no compatibility. `benchmarks/` still holds the material for the old tool. See [issue #32](https://github.com/marknefedov/structured-tools/issues/32).

## Commands

```
st find retry upload after timeout
                           the functions and types that match these keywords best,
                           by file, then the first one in full
st show Heap.Delete        its source, what it uses, who uses it, and its tests
                           (-s: only the source, -n: with line numbers)
st refs Heap.Delete        every use, as the language server resolves it
st rename Heap.Delete=Remove Queue.pop=take        edits all files, or none
st callers Heap.Delete     functions that use it, --depth 3 for their callers
st def 'Heap.*'            where names are declared
st check                   type errors in your edit and in the code that uses it
```

`find` is a keyword search with fixed rules. It uses no AI model, no network and no stored index. It splits identifiers into words, so `clone_cold_cmp_constants` matches "cold", "constant" and "compare", and it ranks each function by where the words appear: a match in the name or file path counts more than one in the body, and rare words count more than common ones.

`show` answers in one step what usually takes a search, a read and another search. It goes by name and needs no language server, so it can be wrong about which of several functions with the same name is meant. `refs` asks the compiler's language server.

Results go to standard output as `path:line:col:text`, the format of `rg --vimgrep`. Everything else goes to standard error. `-` reads targets from standard input, so commands combine:

```sh
rg --vimgrep 'func New' | st refs - --calls --no-tests | cut -d: -f1 | sort | uniq -c
```

`refs --strict` and `rename --strict` exit with status 3 when places are left to check by hand. `rename` has written its files by then. `st --help` has the other options.

## Tell your agent

Put this in `AGENTS.md` or `CLAUDE.md`, or wherever you list installed programs. It has the syntax, so the model does not need to look up the help first:

```
st (code search and reading by name: st find WORDS ranks the functions and types that match keywords and prints the best one; st show -s NAME... prints whole functions or types, and without -s also what they use, their callers and tests; st refs NAME lists every use; st rename Type.old=new edits every file)
```

## What `refs` and `rename` tell you

A language server finds the uses. `st` then searches for every other place the same word appears and explains it: another symbol, a comment or string, a separate module, or something the server could not see, with the reason. Those last ones are listed with a `?` so you can look at them. `rename` does not edit them.

## Install

```sh
cargo install --git https://github.com/marknefedov/structured-tools --branch frontier-tools
```

`find`, `show` and `def` need nothing else. The other commands need the language server for the project on your `PATH`:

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
- `st check` covers at most 400 dependent files and prints at most 100 lines, and rust-analyzer reports fewer errors than `cargo check`. Run the project's own build and tests before you finish.

## License

MIT
