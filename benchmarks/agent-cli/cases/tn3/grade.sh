#!/usr/bin/env bash
set -eu
d=$(cd "$(dirname "$0")" && pwd)
cd "$1"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
echo 'declare const process: { env: { NODE_ENV?: string } }' > "$out/env.d.ts"
tsc --strict --skipLibCheck --target es2022 --module commonjs --rootDir src --outDir "$out" src/lruMemoize.ts "$out/env.d.ts" || exit 1
NODE_ENV=production node "$d/probe.cjs" "$out"
