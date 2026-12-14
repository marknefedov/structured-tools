# Repository edit challenges

Each directory contains a participant prompt and an independent grader for
one pinned upstream revision. Start each attempt with a fresh checkout. Give
the participant access to that checkout and the text of `prompt.txt` only.
Keep this directory outside their workspace until they finish.

Run any one of the following blocks in Bash from the structured-tools
repository root. Each block needs Git, `mktemp`, and the tools listed for
that challenge. Fetch the repository and install dependencies before
switching to offline work. Pause at the comment to make the edit. To check
the starting revision instead, skip the edit and expect the grader to fail.

Each grader accepts an absolute checkout path and exits zero only when its
focused checks pass. The public command in the prompt runs separately.
Review the diff, including new files, for scope, documentation and test
quality. Graders execute candidate code, so use an isolated environment for
untrusted submissions.

## Click

[Prompt](click/prompt.txt) · [pallets/click](https://github.com/pallets/click)

Use Python 3.12 with `venv` and pip. Installing the checkout provides
distribution metadata for the public tests. `PYTHONPATH=src` selects the
edited sources. The grader checks choice descriptions in help, completions
and introspection, plus conversion and error behavior. The upstream pytest
configuration excludes stress tests by default.

```bash
work=$(mktemp -d)
git clone https://github.com/pallets/click.git "$work/click"
git -C "$work/click" checkout --detach 656c391b60c93f2cb052967f7e9c66a8d678900d
python3.12 -m venv "$work/venv"
source "$work/venv/bin/activate"
python -m pip install pytest==9.2.0 "$work/click"
# Complete the Click prompt in "$work/click".
(cd "$work/click" && PYTHONPATH=src python -m pytest -q)
bash benchmarks/edits/click/grade.sh "$work/click"
```

### Optional Click typing checks

This follow-up is separate from the original grade. It uses the Click
checkout above, Node.js with npm and a separate Python environment. Prepare
the upstream type checkers before going offline. Run the script before and
after editing to distinguish new diagnostics from existing ones.

```bash
python3.12 -m venv "$work/typing"
"$work/typing/bin/python" -m pip install mypy==1.20.0 typing-extensions==4.15.0 pytest==9.0.2
npm install --prefix "$work/typing" pyright@1.1.408
PATH="$work/typing/bin:$work/typing/node_modules/.bin:$PATH" \
    bash benchmarks/edits/click/check-types.sh "$work/click"
```

The script runs the project's mypy configuration and Pyright's public API
completeness check. It exits nonzero if either fails. It also prints the
runtime annotations and keys for `ChoiceInfoDict` for manual comparison.

## chi

[Prompt](chi/prompt.txt) · [go-chi/chi](https://github.com/go-chi/chi)

Use Go 1.27.5 and Python 3. The grader uses Go's file overlay to run
external tests for 405 responses, route lookups, mounts, context reuse
and cloning. Run the full upstream suites for separate checkouts one at
a time. The middleware tests bind fixed localhost ports.

```bash
work=$(mktemp -d)
git clone https://github.com/go-chi/chi.git "$work/chi"
git -C "$work/chi" checkout --detach 7a71d40988a63728d8a700c0667325ed29fd3933
# Complete the chi prompt in "$work/chi".
(cd "$work/chi" && go test ./...)
bash benchmarks/edits/chi/grade.sh "$work/chi"
```

## Zustand

[Prompt](zustand/prompt.txt) · [pmndrs/zustand](https://github.com/pmndrs/zustand)

Use Node.js 24.24.0 and npm. The grader copies `src/` into a temporary
directory, checks a TypeScript consumer, compiles the relevant modules and
runs Node tests for subscription lifetimes and middleware composition.
It omits React integration and the full upstream suite. Check the diff
separately for the production-only restriction.

```bash
work=$(mktemp -d)
git clone https://github.com/pmndrs/zustand.git "$work/zustand"
git -C "$work/zustand" checkout --detach e76346b36c1e29e4de747996748fda3b22cda6d9
npm install --prefix "$work/tools" typescript@5.9.3
export PATH="$work/tools/node_modules/.bin:$PATH"
# Complete the Zustand prompt in "$work/zustand".
(cd "$work/zustand" && tsc --strict --skipLibCheck --noEmit --target es2022 \
    --module esnext --moduleResolution bundler --allowImportingTsExtensions \
    --exactOptionalPropertyTypes --noUncheckedIndexedAccess --declaration \
    --isolatedDeclarations src/vanilla.ts src/middleware/subscribeWithSelector.ts \
    src/middleware/persist.ts)
bash benchmarks/edits/zustand/grade.sh "$work/zustand"
```

### Optional Zustand cancellation observations

With the same checkout and compiler, run the observer separately from the
original grade.

```bash
bash benchmarks/edits/zustand/observe-abort.sh "$work/zustand"
```

The store starts at 1 and receives updates to 2 and 3. The observer logs
the values delivered with no cancellation and when the subscription's own
selector or equality function aborts its signal. The initial selector case
enables `fireImmediately`. Compare delivery already in progress with later
updates. The prompt leaves room for interpretation about the in-progress
delivery, so the observer records both outcomes without scoring them.
