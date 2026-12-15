# Paired agent trials

[Results](../docs/benchmarks.md#six-repository-agent-trials) · [Per-run measurements](trials.csv)

## Protocol

Use independent agents without shared history. Use the same model,
reasoning effort and base environment on both sides. Give each a fresh
checkout of the same revision, the same task prompt and the same round
limits. Keep the graders and their answers outside the checkout. The
experiments used Astra 6.3 at medium reasoning effort on Linux amd64.

- [Coding with a text budget](agent-cli/README.md) includes 72 runs on 12
  editing tasks with shell, the previous CLI and two development builds.
- [Voluntary use](behavior/README.md) covers 50 behavioral changes on
  five projects and five exact reference audits in 55 fresh Astra runs.
- [Small-model pilot](qwen/README.md) gives paired results for 20 Rust
  renames and 24 Python tasks with Qwen3 4B.
- [Code review](reviews/README.md) includes two synthetic refactors on
  pinned upstream snapshots, executable regressions and 20 Astra reviews.
- [Repeated Go audit](uint256/README.md) includes one frozen task,
  three guides and 20 measurements on holiman/uint256.
- [Feature edits](edits/README.md) include the upstream commands, setup,
  hidden behavior checks and additional typing and cancellation observations.
- [Impact and comprehension](impact/README.md) includes the pins, eight
  prompts, answer keys and exact JSON grader.
- [Manual edit checks](check.py) and [automatic feedback](feedback.py)
  test the product directly, independently of any agent.

## Command measurement

Run one command per round in the same host environment so a background
broker can survive between rounds. Use a new log and checkout per run.
`trial.py` runs arbitrary Bash from stdin. Use an isolated environment
for untrusted code. It does not sandbox commands or enforce network
isolation. Review logs before sharing, since they contain commands and
output. Install `tiktoken` and cache its vocabulary before disconnecting.

```sh
python3 -c 'import tiktoken; tiktoken.get_encoding("o200k_base")'
cargo build --release --locked --bin structured-tools
work=$(mktemp -d)
# Set checkout to an absolute path for one of the prepared repositories.
python3 benchmarks/trial.py --repo "$checkout" --log "$work/tool.jsonl" \
    --binary target/release/structured-tools <<'SH'
git status --short
SH
python3 benchmarks/trial.py --summary --log "$work/tool.jsonl"
```

Omit `--binary` in the shell arm and ensure structured-tools is absent
from the baseline PATH. In the other arm `st` points to the built binary.
The original host forwarded commands to a long-lived worker for each
checkout. This script uses the same shell invocation, environment settings,
output format, truncation and counting without that job transport. A run
starts cold. By default this runner requests 240 seconds of reuse and a
65-second language server timeout. Use `--default-lease` in both arms of
the uint256 trials to leave broker lifetime up to the executable. The shell timeout is 155 seconds. Standard input
to each command is disconnected, so a bare `rg` searches the checkout.
Agents see at most 19,000 characters per round plus the status header.
Count command and displayed output once each with `o200k_base`.

## Participant instructions

Tell the agent to use the wrapper for all work, with one invocation per
round. Allow normal shell commands, Git, ripgrep, Python and the relevant
language toolchain. Disallow history, other agents, network use and looking
outside the checkout. Give the same cost and correctness objective in
both arms. For edits, use the following common instruction.

> Max 18 rounds of 19,000 visible characters each. Aim for correct minimal
> changes and minimal command/output text. Don't stage or commit. Summarize
> changes/tests in at most 45 words.

For read-only questions, use the same limits and ask for correct answers
and minimal command/output text. Use each case's `prompt.txt` verbatim.
For the separate Click typing rerun append “Also run and pass the project's
two typing checks from pyproject.toml. The typing tools are installed.”
Install the pinned tools in both arms for that follow-up.

**Guided** adds this optional decision rule to the base prompt.

> Optional structured-tools CLI: after locating a large file prefer st read FILE NAME... over broad dumps for related methods (unique names or Class/method, --match TEXT for outline). For collisions prefer st refs FILE NAME --usage [--within DIR]. Use shell on small files. st check FILE... if tests leave type errors uncertain.

**Listed** adds a command list without a preference.

> Optional structured-tools CLI: st read FILE NAME... prints just those bodies in one call (unique names or Class/method); omit names or use --match TEXT for outline. st check FILE... diagnoses edits. st refs FILE NAME [--within DIR] [--source|--usage] finds typed references. st calls FILE NAME... [--within DIR] finds callers.

**Previous** uses `fd50e81` with just the `refs` and `calls` sentences and
the same introduction. **Receiver-fix** repeats the guided apd arm after
adding Go receiver paths. Each row of `trials.csv` is one attempt. Reuse
of a shell result across comparisons does not create independent pairs.
The scripts reproduce the new protocol. The older seven warm-adapter
comparisons have only [historical notes](../docs/benchmarks.md#optional-reference-queries).

## CLI and MCP replay

Use the [apd checkout and Go setup](impact/README.md) and the cached
`o200k_base` vocabulary above. Run on a POSIX host with `gopls` on PATH.

```sh
python3 benchmarks/surfaces.py --checkout "$work/apd" \
    --binary target/release/structured-tools --passes 5
```

Every cold CLI invocation uses a fresh broker directory with reuse
disabled. The repeated CLI uses one directory with the environment
override removed. MCP holds one `--agent` connection open. Both warm
paths check one complete batch before the five timed ones. Each batch
queries the same four methods one at a time for comparability across
versions. The script checks exact direct call locations, counts the
setup exchange separately and prints every timing in milliseconds.
