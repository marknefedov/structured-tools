# structured-tools

[![Ask DeepWiki](https://img.shields.io/badge/Ask-DeepWiki-4f46e5)](https://deepwiki.com/marknefedov/structured-tools)
[![CI and release](https://github.com/marknefedov/structured-tools/actions/workflows/ci.yml/badge.svg?branch=master)](https://github.com/marknefedov/structured-tools/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/marknefedov/structured-tools)](https://github.com/marknefedov/structured-tools/releases/latest)
[![MIT license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Share a language server and its index across compatible editor windows, coding
agents, or both. One Rust binary provides three interfaces.

- **LSP multiplexer** — run your editor's language server through the proxy.
  Compatible sessions reuse the same process. Conflicting edits get a separate
  session so each editor keeps its own view.
- **MCP server** — give agents tools for symbol search, navigation, diagnostics
  and edits. It works with no editor open. With a connected editor, agents can
  read unsaved buffers and send changes through the editor's undo stack.
- **[Command line](#short-commands-for-agents)** — read declarations on disk,
  preview a cross-file rename or summarize a test run from a shell.

```text
Editor A ── LSP proxy ──┐                         ┌── rust-analyzer
Editor B ── LSP proxy ──┼── broker per worktree ──┼── gopls
Agent    ── MCP server ─┘                         └── clangd, …
```

The broker starts on demand. [Agent mode](docs/mcp.md#on-demand-tools)
keeps the language server warm for two minutes between sessions.
Install the language servers you need separately. Only open trusted projects,
since language servers can run build scripts.

## Install

### With mise

```sh
mise use -g github:marknefedov/structured-tools
mise exec -- structured-tools --help
```

If you manage tools in a global [mise](https://mise.jdx.dev/) config, merge
the entry below into `[tools]` and run `mise install`.

```toml
[tools]
"github:marknefedov/structured-tools" = "latest"
```

The [GitHub backend](https://mise.jdx.dev/dev-tools/backends/github.html)
checks attestations when available. Starting with the first signed release,
you can require a signed manifest with
`mise use -g packslip:marknefedov/structured-tools` instead. Update either
installation with `mise upgrade`.

> Older `build-*` releases support the LSP proxy and MCP for a single project.
> For managed shims and multi-project MCP, use a release that lists `shim` in
> `--help` or [build from source](#build-from-source).

### Manual download

Extract the archive for your platform and put the executable on `PATH` or
use its absolute path in your client.

| Platform | Archive |
| --- | --- |
| Windows x64 | [structured-tools-windows-x64.zip](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-windows-x64.zip) |
| Linux x64 | [structured-tools-linux-x64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-x64.tar.gz) |
| Linux ARM64 | [structured-tools-linux-arm64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-linux-arm64.tar.gz) |
| macOS ARM64 | [structured-tools-macos-arm64.tar.gz](https://github.com/marknefedov/structured-tools/releases/latest/download/structured-tools-macos-arm64.tar.gz) |

Compare the archive's SHA-256 hash with [SHA256SUMS](https://github.com/marknefedov/structured-tools/releases/latest/download/SHA256SUMS).
The GitHub CLI can verify an attested archive. Replace the filename below
with the one you downloaded.

```sh
gh attestation verify structured-tools-windows-x64.zip --repo marknefedov/structured-tools
```

### Build from source

Install stable Rust and a C compiler for the bundled Tree-sitter grammars.
From the repository root, run `cargo install --path . --locked`.
To build without installing, run `cargo build --release --locked` and use
`target/release/structured-tools` (`structured-tools.exe` on Windows).

## Share a language server across editors

Set each editor's language server command to `structured-tools` and pass
`lsp`, `--`, the server executable and its arguments as separate values.
These examples show the complete command lines for Rust, TypeScript and C++.

```sh
structured-tools lsp -- rust-analyzer
structured-tools lsp -- typescript-language-server --stdio
structured-tools lsp -- clangd --background-index
```

Try two windows of the same editor in one Git worktree. The broker reuses a
process when the executable, arguments and LSP initialization parameters match.
Different worktrees get separate brokers. Editors with different capabilities
can use separate servers even in the same worktree.

See [Zed](docs/editors.md#zed) for a direct launch configuration,
[VS Code and Cursor](docs/editors.md#vs-code-and-cursor) for extensions that
accept only an executable path, or [PATH shims](docs/sharing.md#path-shims)
for editors that find servers on `PATH`.

## Connect an MCP client

Register a local stdio server with command `structured-tools`. One registration
can serve multiple languages and worktrees. With no arguments the client sees
all 25 tools. For clients that refresh the tool list, use **`--agent`** to
[start with six tools and load others on demand](docs/mcp.md#on-demand-tools).
In a client that uses `mcpServers`, the agent configuration looks like this.

```json
{
  "mcpServers": {
    "structured-tools": { "command": "structured-tools", "args": ["--agent"] }
  }
}
```

See [T3 Code](docs/editors.md#t3-code), [VS Code](docs/editors.md#vs-code),
[Cursor](docs/editors.md#cursor) and [Zed](docs/editors.md#zed) for the exact
settings. To check the connection, try this request in your agent.

> Use structured-tools to read a function by name. Load the status tool
> if needed and check which language server handled that file.

For the workflows below, [build from source](#build-from-source) if
`structured-tools impact --help` is unavailable. The initial
agent catalog takes **1,573 tokens** versus 4,690 for the full list (66%
less) including the `tools/list` wrapper in compact JSON with `o200k_base`. Clients vary in how they present tools.

`read_symbol`, `referencing_symbols`, `incoming_calls` and applied
`rename_symbol` results default to compact JSON. Pass `"format":"full"`
for metadata. Calls and renames can return a separate [review of possible
omissions](docs/mcp.md#reviewing-possible-omissions). Inspect those matches
before counting them or changing code.

To share unsaved changes, [connect the editor through LSP](docs/editors.md#share-a-language-server-across-editors)
in the same worktree. The broker cannot join a server an editor already
started directly.

## Short commands for agents

If `structured-tools peek --help` is unavailable, [build from source](#build-from-source).
For a quick read or a noisy test, these examples work from this checkout.

```sh
structured-tools peek src/symbols.rs --match resolve
structured-tools peek src/symbols.rs resolve_rows selection
structured-tools verify -- cargo test --locked
```

- **Read a saved file.** `peek` uses local syntax for Go, Python, Rust,
  JavaScript and TypeScript, including JSX and TSX. With no names it lists
  declarations and one-based line numbers. Give up to 16 names or paths
  such as `Client/send`. Bodies share 6 KiB by default. Use `--full` for
  the omitted text. A partial outline can miss declarations. For unsaved
  editor buffers and other languages, use `read`.
- **Check an edit.** `verify --` runs the trusted command you supply. It
  reports exit status, samples warnings and skips on success, and shows
  likely errors and the end of the log on failure. Run the command directly
  for the full context. It inherits your environment and has no sandbox or
  runtime limit.
- **Rename across files.** Use the language server to preview changes.
  Add `--full` to see the plan. Only `--apply` requests a fresh rename and
  writes changes. Check the diff, comment warnings and tests afterwards.
  For instance, in a disposable checkout of holiman/uint256 with gopls installed,
  use the qualified receiver to distinguish `Int.Add` from `big.Int.Add`.

```sh
structured-tools rename uint256.go Int/Add Sum
structured-tools rename uint256.go Int/Add Sum --apply
git diff
structured-tools verify -- go test ./...
```

For Go migrations that must preserve every comment byte, add
`--keep-comments` to **both** preview and apply. This leaves even the
old name in declaration comments. Review documentation separately.

See [command limits and review hints](docs/mcp.md#shell-commands).

## Choosing a workflow

| Task | Start with | What to check |
| --- | --- | --- |
| Find a literal or inspect a small local change | Shell search and a narrow file read | Expand only if the result is ambiguous |
| Understand behavior across files | [`read_symbol` with `context:true`](docs/mcp.md#understand-a-function) | Source, caller lines, callees and local diagnostics in one response |
| Find implementations of an interface | [`implementations` with compact output](docs/mcp.md#compact-implementation-and-reference-locations) | Inspect the relevant methods and tests |
| Distinguish same-named methods | [`refs` or `references`](docs/mcp.md#reference-views) with a qualified name | Check other uses such as callbacks and code outside the active build |
| Trace several functions | [`incoming_calls` with `names`](docs/mcp.md#batch-callers) per defining file | Inspect flagged discrepancies and gaps in coverage |
| Move statements into a helper | [`extract_function`](docs/mcp.md#extract-a-function) | Review the preview before applying, then check the diff and run tests |
| Fix a bug | Write a failing test, inspect the affected function, make the smallest change | Inspect edit feedback and rerun the test |

Applied edits include [automatic feedback](docs/mcp.md#automatic-edit-feedback)
from the editing language server. A new error can appear in the same response
as the edit, for example `app.go:3 error undefined: broken`. Look for
`unchecked` when coverage is incomplete and `check_callers` when a signature
may have changed. For a changed signature, `feedback.callers` can show
new errors in up to two untouched files. Keep running tests even when
no new error appears.
For rapid intermediate edits, `"feedback":false` skips the check.
See [measurements by language](docs/benchmarks.md#automatic-edit-feedback).

For a shell agent, give a short rule for choosing a command. This is the
[guide we tested](benchmarks/README.md) with `st` referring to the executable.

> After locating a large file prefer `st read FILE NAME...` over broad dumps
> for related methods (unique names or `Class/method`, `--match TEXT` for
> outline). For collisions prefer `st refs FILE NAME --usage [--within DIR]`.
> Use shell on small files. `st check FILE...` if tests leave type errors uncertain.

For example, from this checkout, read two functions together and check
the definition and a caller after an edit. Adjust the idle time to suit
the workspace. The `read`, `check`, `impact`, `refs`, `rename` and `calls` commands keep
the server available for another **60 seconds** by default.

```sh
export STRUCTURED_TOOLS_KEEP_WARM_SECS=120
structured-tools read src/symbols.rs resolve_rows selection
structured-tools check src/symbols.rs src/tools.rs
```

`check` shows errors and warnings and exits nonzero on errors or failed
checks. Include changed dependencies alongside their callers. If you
changed a signature and don't know the callers, use, for example,
`structured-tools check mux.go --uses mapFromPairsToString` in gorilla/mux.
It checks the definition and up to 15 files with references in the active
build. Run project tests and type checks as well.
See [manual edits](docs/mcp.md#checking-manual-edits).

To inspect who might depend on a change, save the file and run
`structured-tools impact src/symbols.rs` on its unstaged Git diff.
Or give it specific names, for example `structured-tools impact uint256.go Int.Add`
in holiman/uint256. It samples up to three uses and two test references
per symbol. [A sample](docs/mcp.md#sampling-the-impact-of-an-edit) can miss
indirect calls and files outside the active build.

From a Go toolchain's `src` directory, for example, use the
first command below to distinguish multiplication on integers from
multiplication on rational numbers. The second shows source and byte
columns for edits.

```sh
structured-tools refs math/big/int.go '(*Int).Mul' --root . --within math/big --usage
structured-tools refs math/big/int.go '(*Int).Mul' --root . --within math/big --source
```

For several methods declared in one file, batch up to 16 names.
In [uint256](benchmarks/uint256/README.md), for example, the language
server distinguishes `Int` from `big.Int`. The split between likely
calls and other uses is syntactic. `--usage-source` includes source for
the latter. Check `other_sites`, errors, omitted lines and build scope.

```sh
structured-tools refs uint256.go Int/Add Int/Mul Int/Lsh Int/Uint64 --usage-source
```

Add `--exclude-tests` for production paths or `--coverage` for the server
root and reported indexing state. An idle server can still miss uses.

For several direct caller queries in this repository, use the batch command.

```sh
structured-tools calls src/symbols.rs resolve_rows selection --within src --summary
```

For short-lived sessions on a memory budget, set
`STRUCTURED_TOOLS_KEEP_WARM_SECS=0`. Repeated queries can take longer
if the server has to reindex.

## Benchmarks

### Does it help a coding agent?

**For frontier agents like Astra 6.3, keep the tool optional.** In
[72 coding runs](docs/benchmarks.md#coding-with-a-text-budget) on 12 tasks,
every arm passed all focused checks. Offering the revised commands with a
short guide used 4.0% less command, output and guide text than shell at
a 3,200-token limit and 2.1% more at 1,600. We have no evidence of a
general accuracy gain or lower model billing.

In [50 behavioral reviews](docs/benchmarks.md#voluntary-tool-use), Astra
correctly judged every change with the shell alone. It never chose the
CLI in ten batches when listed by name. Automatic reports added 20.1%
more command and output text. On five exact reference audits it chose
the CLI once when listed and twice with a guide.

**Smaller models can benefit on precise edits.** In an earlier
[Qwen3 4B pilot](benchmarks/qwen/README.md), offering a semantic rename
raised correct Rust edits from 7/20 to 15/20 at 3% more model tokens.
Python renames stayed at 2/8. The models faced different tasks, so
these experiments cannot establish a cutoff by model size.

**Astra saved the most text on methods with common names.**
In [six impact audits](docs/benchmarks.md#six-repository-agent-trials),
Astra 6.3 found the exact same 310 references using 54% less command and
output text with the optional CLI. A cold Kubernetes lookup took most of
the extra time. We saw **no overall accuracy advantage**.

| Astra 6.3, one pair per task | Shell tokens | Guided CLI tokens | Seconds in commands, shell → CLI |
| --- | ---: | ---: | ---: |
| 6 impact audits in Kubernetes, VS Code and apd | 24,388 | 11,226 | 5.2 → 59.2 |
| 2 behavior questions in Kubernetes and VS Code | 5,738 | 4,828 | 0.1 → 17.2 |
| 3 feature edits in Click, chi and Zustand | 24,162 | 21,715 | 43.7 → 43.3 |
| **11 pairs** | **54,288** | **37,769** | **48.9 → 119.7** |

Both arms passed all original checks. Extra project typing checks later
failed on **both** Click patches. Astra chose the tool on 10/11 tasks.
Excluding the shell-only Zustand pair leaves 32.3% less measured text.
Including the short guide on all 11 leaves **29.1% less**. These are
single runs with different builds during development. Token counts exclude
reasoning, final answers, history replay and caching. Billing was unavailable.

In [20 additional code reviews](docs/benchmarks.md#reviewing-proposed-changes)
on gorilla/mux and reduxjs/reselect, both groups found all four seeded
defects on every repetition. Offering `check --uses` increased total command
and output text by 2.6%. For small changes with a fast compiler, start with
the project's own checks.

The [earlier warm adapter](docs/benchmarks.md#optional-reference-queries)
measured 22.5% less text on the six tasks where Astra actually used it.
That adapter and these CLI trials paid no MCP catalog cost. With native
`--agent`, the initial tools and instructions now cost 1,638 tokens
including `references`. Paying that on every fresh task can erase the
savings. The [trial scripts and prompts](benchmarks/README.md) let you
measure your own setup.

[Five fresh pairs on uint256](docs/benchmarks.md#repeated-go-audit) found
all 87 uses in both arms. With the first guide, median command and output
tokens rose from **1,163 to 1,279**, while the mean fell from 3,843 to
1,963. Three shell agents wrote efficient Go analyzers. Two read thousands
of tokens of search output. A later prompt explaining what the language
server verifies had a median of 913 on this same task. The result depends
on how the agent checks its work.

The [research comparison](docs/benchmarks.md#what-retrieval-studies-show)
includes a reanalysis of 144 published Claude episodes. On Hono, LSP
alone improved reference F1 and used 11.6% fewer reported tokens than
grep alone. With both available, the agent used both searches in 17/18
runs and spent 29.2% more tokens than grep alone. Those trials used a
different tool implementation and scoring method.

#### Earlier trials with a required first lookup

Astra 6.3 used less tool context on the broad Rust tasks. Plain search
used less on the smaller, directory-scoped questions. Both approaches
produced the same final edits after verification.

| Task | Shell only | Start with structured-tools, then verify in the shell | Change in command and result tokens |
| --- | ---: | ---: | ---: |
| 32 Rust navigation questions | 31/32 and 32/32 | 32/32 | 15,396 → 9,180 (−40.4%) |
| 8 Rust renames | 224/224 | 224/224 | 10,818 → 7,741 (−28.4%) |
| 24 Python, Go and TypeScript navigation questions | 24/24 | 24/24 | 3,767 → 5,065 (+34.5%) |
| 12 Python, Go and TypeScript renames | 83/83 | 83/83 | 5,061 → 5,391 (+6.5%) |

The rename scores count exact identifier changes. Rust shell token counts
average two runs. The other columns show one run per assignment. Rust navigation
used four previously identified Bevy features. The Rust runs used an earlier
build, before automatic text checks. These small samples show no clear
accuracy gain. Token counts exclude reasoning, prompts and tool definitions.

### Do agents benefit when they choose the tools?

In a [follow-up with optional tools](docs/benchmarks.md#optional-tool-trials),
Astra identified the same TypeScript casing bug with **17–31% less** command
and result text. On a small Gin bug fix and helper extraction, the two runs
used **24–63% more**. All three Gin patches passed the same regression and
generated tests. The optional caller trials also cost more than the earlier
shell run. We found no reliable repository-size threshold or overall
accuracy improvement. Choose based on how much code the agent must inspect.

In a [Godot C++ audit](docs/benchmarks.md#godot-c-engine-audit) on a
4.59-million-line checkout including dependencies, an early clangd query
found 3 of 24 direct calls. A warm index found all 24 plus four binding
registrations. The source check flagged all four. Astra answered both
review tasks correctly with either workflow. In the final pair, optional
tools used **7.7% less** command and result text on the five-method review
and **47.5% more** on the shared-name review. Each comparison is one run
per workflow. In [four more paired runs](docs/benchmarks.md#repeated-comparison-on-two-more-godot-reviews)
across two other Godot reviews, both workflows answered correctly.
Optional tools used **9.5% more** text overall, even though the compact
result now captures all 19 compiler-confirmed Basis call positions.

[Context and resource checks](docs/benchmarks.md#context-and-resource-checks)
found the same 32 of 35 known callers in seven repositories with a
bounded contextual read as with four separate calls. The overview used
**82.4% fewer response bytes**. Warm caller batches roughly halved CPU
time in Go and TypeScript. Python showed no CPU improvement. Memory varied
by project. These measurements do not establish lower total model usage.

Across seven codebases in Rust, Go, Python, TypeScript and C++, nine
navigation and rename operations passed **308/315** targeted checks.
Four more structural edit checks per symbol passed **140/140** after
fixing a deletion guard. The probe checks specific locations and behaviors.
It does not prove that the server found every reference.

See [the paired runs](docs/benchmarks.md#astra-with-and-without-structured-tools)
and [language server checks](docs/benchmarks.md#language-server-checks)
for per-project results, answer keys and reproduction steps.

### Compact responses

Compact JSON used **79.7% fewer tool-result tokens** than full JSON across
24 symbols. For each symbol we compared `read_symbol` and `referencing_symbols`
using rust-analyzer. All 24 source bodies matched the files on disk. All 382
returned references kept their path, line and enclosing symbol.

| Repository | Symbols | References | Full tokens | Compact tokens | Reduction |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Bevy](https://github.com/bevyengine/bevy/blob/477989b499decacf02fc2ad42d44ac87582ff893/crates/bevy_app/src/app.rs) | 12 | 233 | 31,672 | 6,105 | 80.7% |
| [rust-analyzer](https://github.com/rust-lang/rust-analyzer/blob/ff273878e4617eb21b16406673b1fa4faa5b6632/crates/syntax/src/algo.rs) | 12 | 149 | 18,990 | 4,163 | 78.1% |
| **Total** | **24** | **382** | **50,662** | **10,268** | **79.7%** |

Reference lists accounted for most of the savings. They shrank by 83.7%,
while source reads shrank by 37.1%.

### Astra 6.3 code navigation

For eight symbols per repository, Astra counted distinct direct call-site
lines and files. Each run saw one fixed batch of search results and could
make no further searches. Both counts had to match the source to score.

| Search results | Evidence tokens | Exact answers |
| --- | ---: | ---: |
| Whole-word ripgrep matches | 5,372 | 15/16 |
| Full reference JSON | 15,278 | 15/16 |
| Compact reference JSON | 2,587 | 15/16 |

Compact results used **51.8% fewer evidence tokens** than ripgrep at the
same score. Counts in both tables use `o200k_base` and exclude prompts,
reasoning and generated answers. This test measures how much text the agent
reads and how accurately it interprets that text.

**Cargo features affect coverage.** Both JSON formats missed two calls to
Bevy's `App::is_plugin_added` behind disabled features. Enabling
`bevy_dev_tools/bevy_ci_testing` and `bevy_dev_tools/screenrecording` in
rust-analyzer restored both calls. In a separate Bevy rerun, Astra scored
8/8 with each JSON format.

### Finding call sites

For file paths and line numbers, try [`incoming_calls` with compact output](docs/mcp.md#call-lines-by-file).
In a [32-question follow-up](docs/benchmarks.md), grouping calls by file
used **49.2% fewer evidence tokens** than compact references (4,106 vs.
8,082). With both formats, Astra scored 28/32 under default Cargo features
and 32/32 after enabling the features that covered seven missing Bevy calls.
Use full output when you need caller names or exact ranges.

## Documentation

| Guide | What it covers |
| --- | --- |
| [Editor and agent setup](docs/editors.md) | Client settings, mise paths and verification |
| [Language server sharing](docs/sharing.md) | Session matching, shims, troubleshooting and broker lifecycle |
| [Configuration](docs/configuration.md) | Server discovery, project trust, custom servers and environment variables |
| [Benchmarks](docs/benchmarks.md) | Paired agent tasks, language server checks and reproduction steps |
| [MCP tools](docs/mcp.md) | Arguments, examples, position encodings and edit safeguards |
| [Contributing](CONTRIBUTING.md) | Local checks, integration tests and releases |

## License

[MIT](LICENSE)
