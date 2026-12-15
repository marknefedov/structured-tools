#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || $1 != /* || ! -f $1/src/vanilla.ts ]]; then
    echo "Usage: bash grade.sh ABSOLUTE_ZUSTAND_CHECKOUT_DIR" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R "$1/src" "$work/"
cp "$here"/{contract.ts,runtime.test.cjs} "$work/"
cd "$work"
flags=(--strict --target es2022 --skipLibCheck --exactOptionalPropertyTypes
       --noUncheckedIndexedAccess --declaration --isolatedDeclarations)
# Report runtime failures too if only the consumer type checks failed.
status=0
tsc "${flags[@]}" --noEmit --module esnext --moduleResolution bundler \
    --allowImportingTsExtensions contract.ts || status=1
tsc "${flags[@]}" --module commonjs --rewriteRelativeImportExtensions \
    --noEmitOnError --rootDir . --outDir out src/vanilla.ts \
    src/middleware/subscribeWithSelector.ts src/middleware/persist.ts
node --test --test-reporter=spec runtime.test.cjs || status=1
exit "$status"
