#!/usr/bin/env bash
set -eu
d=$(cd "$(dirname "$0")" && pwd)
cd "$1"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
node "$d/structure.cjs" src/middleware/persist.ts
tsc --strict --skipLibCheck --target es2022 --module commonjs --rewriteRelativeImportExtensions --rootDir src --outDir "$out" src/vanilla.ts src/middleware/persist.ts || exit 1
node "$d/probe.cjs" "$out"
