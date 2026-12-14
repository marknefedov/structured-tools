#!/usr/bin/env bash
# Optional follow-up. Record deliveries without scoring the in-progress update.
set -euo pipefail

if [[ $# != 1 || $1 != /* || ! -f $1/src/vanilla.ts ]]; then
    echo "Usage: bash observe-abort.sh ABSOLUTE_ZUSTAND_CHECKOUT_DIR" >&2
    exit 2
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$1"
tsc --strict --skipLibCheck --target es2022 --module commonjs \
    --rewriteRelativeImportExtensions --noEmitOnError --rootDir . --outDir "$work" \
    --exactOptionalPropertyTypes --noUncheckedIndexedAccess --declaration \
    --isolatedDeclarations src/vanilla.ts src/middleware/subscribeWithSelector.ts
cd "$work"
node - <<'JS'
const { createStore } = require('./src/vanilla.js')
const { subscribeWithSelector } = require('./src/middleware/subscribeWithSelector.js')
const { getEventListeners } = require('node:events')

for (const abortAt of ['none', 'equalityFn', 'selector', 'initialSelector']) {
  const store = createStore(subscribeWithSelector(() => ({ n: 1 })))
  const controller = new AbortController()
  const { signal } = controller
  const delivered = []
  const stop = store.subscribe(
    ({ n }) => {
      if (abortAt === 'selector' && n === 2) controller.abort()
      if (abortAt === 'initialSelector' && n === 1) controller.abort()
      return n
    },
    n => delivered.push(n),
    {
      signal,
      fireImmediately: abortAt === 'initialSelector',
      equalityFn: () => {
        if (abortAt === 'equalityFn') controller.abort()
        return false
      },
    },
  )
  store.setState({ n: 2 })
  store.setState({ n: 3 })
  stop()
  const listenersAfterStop = getEventListeners(signal, 'abort').length
  console.log(JSON.stringify({ abortAt, delivered, aborted: signal.aborted, listenersAfterStop }))
}
JS
