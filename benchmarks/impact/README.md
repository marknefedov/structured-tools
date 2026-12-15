# Signature impact audits

Each case asks for direct calls and other uses of one symbol, grouped by
repository-relative path and one-based identifier line. To evaluate an agent,
give it only the linked prompt and a fresh checkout. Keep the answer keys and
runner outside the participant's workspace.

| Case | Checkout | Symbol |
| --- | --- | --- |
| [resource-map](resource-map/prompt.txt) | VS Code | `ResourceMap<T>.get` |
| [text-span](text-span/prompt.txt) | VS Code | `Range.fromTextSpan` |
| [cached-response](cached-response/prompt.txt) | VS Code | `CachedResponse<T>.execute` |
| [scheduler-heap](scheduler-heap/prompt.txt) | Kubernetes | `(*Heap[T]).Delete` |

## Grade a saved answer

Run from the structured-tools repository root with Python 3.9 or later.
This mode needs only the Python standard library and the benchmark files.

```sh
python3 benchmarks/impact/run.py resource-map --answer answer.json
```

Save the participant's JSON without Markdown fences. The runner compares
parsed objects, preserving the order and multiplicity of line numbers. It
rejects duplicate keys at any depth and requires positive integer lines.
The Go prompt uses `calls` where the TypeScript prompts use `call_like`.
Only live replay converts the CLI's `call_like` key to `calls` for Go.

## Replay a lookup offline

Prepare the selected checkout and tools before disconnecting. Use Git and
a build of structured-tools with `refs --within DIR --usage`. Supply its
path with `--binary`, set `STRUCTURED_TOOLS`, or put `structured-tools` on
`PATH`. The runner checks for a clean checkout at the pinned commit.

- [VS Code 1.105.0](https://github.com/microsoft/vscode/tree/03c265b1adee71ac88f833e065f7bb956b60550a)
  at `03c265b1adee71ac88f833e065f7bb956b60550a`. Use Node.js 24.24.0 with
  TypeScript 5.9.3 and typescript-language-server 6.1.0 on `PATH`.
  Install these tools separately from VS Code. Its TypeScript extension
  has its own tsconfig and the checkout supplies VS Code declarations.
- [Kubernetes v1.34.0](https://github.com/kubernetes/kubernetes/tree/f28b4c9efbca5c5c0af716d9f2d5702667ee8a45)
  at `f28b4c9efbca5c5c0af716d9f2d5702667ee8a45`. Use Go 1.27.5 for
  Linux amd64 with gopls 0.25.0 on `PATH`, the vendored dependencies and
  default build tags.

For example, prepare both repositories and a local binary in a shell.

```sh
work=$(mktemp -d)
git clone --depth 1 --branch 1.105.0 https://github.com/microsoft/vscode.git "$work/vscode"
git clone --depth 1 --branch v1.34.0 https://github.com/kubernetes/kubernetes.git "$work/kubernetes"
cargo build --release --locked
export STRUCTURED_TOOLS="$PWD/target/release/structured-tools"
```

With the language servers installed, run any case offline in the same shell.

```sh
python3 benchmarks/impact/run.py resource-map --checkout "$work/vscode"
python3 benchmarks/impact/run.py text-span --checkout "$work/vscode"
python3 benchmarks/impact/run.py cached-response --checkout "$work/vscode"
python3 benchmarks/impact/run.py scheduler-heap --checkout "$work/kubernetes"
```

Replay defaults to `STRUCTURED_TOOLS_KEEP_WARM_SECS=0` and
`STRUCTURED_TOOLS_TIMEOUT_SECS=90`. Use a fresh checkout without a running
broker for a cold start. The runner makes one query, with a 180-second
process timeout. It prints wall time including validation and observed
versus expected counts. An error or any difference exits nonzero.

## Answer key provenance

The TypeScript audit used the compiler API to load the extension's tsconfig,
walk identifiers in its source tree, follow aliases and compare declaration
identity. A direct call requires the identifier or its property access to
be the callee. Source review checked inherited map methods, the two converter
namespaces, callback arguments and nested calls with distinct receivers.

The Go audit enumerated selectors in build-matched files including tests
with `go/build`, `go/parser` and `go/ast`. Manual review traced receiver
types through heap constructors, queue fields and generic instantiations,
and checked non-call references against the scheduler's event constants.
Both audits derived line numbers independently of language server output.

## Additional saved-answer cases

Use `--answer` for these four cases. The CLI replay mode above is for
single-symbol signature audits. The same pinned Kubernetes and VS Code
checkouts supply the first two tasks.

- [kubernetes-state](kubernetes-state/prompt.txt) traces ReplicaSet
  expectation counters, expiry and delete errors through
  `pkg/controller/controller_utils.go` and
  `pkg/controller/replicaset/replica_set.go`.
- [vscode-cancellation](vscode-cancellation/prompt.txt) traces stream reads
  and cancellation through `mcpResourceFilesystem.ts` and `cancellation.ts`.
  Both behavior questions use manually checked ordered answer arrays.
- [apd-set](apd-set/prompt.txt) and [apd-cmp](apd-cmp/prompt.txt) separate
  calls to `BigInt` and `Decimal`. Use [cockroachdb/apd](https://github.com/cockroachdb/apd/tree/e9c7a71a857984d501506a2ab1c5e6cc65be937d)
  at `e9c7a71a857984d501506a2ab1c5e6cc65be937d` with Go 1.27.5.
  Generate keys independently with `go/types`. Internal tests count,
  including multiple calls on the same line. From the project root run

```sh
work=$(mktemp -d)
git clone https://github.com/cockroachdb/apd.git "$work/apd"
git -C "$work/apd" checkout --detach e9c7a71a857984d501506a2ab1c5e6cc65be937d
go build -o "$work/key" benchmarks/go_calls.go
(cd "$work/apd" && go mod download)
for method in Set Cmp; do
    (cd "$work/apd" && "$work/key" -apd "$method") > "$work/$method.json"
    case_name=$(printf '%s' "$method" | tr '[:upper:]' '[:lower:]')
    python3 benchmarks/impact/run.py "apd-$case_name" --answer "$work/$method.json"
done
```
