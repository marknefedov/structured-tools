#!/usr/bin/env bash
# Exit 0 for success, 1 for an assertion failure, 2 for setup or runtime errors.
set -euo pipefail
trap 'exit 2' ERR
base=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cp -R "$1/src" "$1/tsconfig.json" "$work/"
bash "$base/../../reviews/reselect/offline.sh" "$work"
cd "$work"
tsc --noEmit
tsc --noCheck --module commonjs --moduleResolution node --target es2021 --outDir out src/index.ts
node --check "$base/probe.cjs"
NODE_ENV=development node "$base/probe.cjs" "$work/out/index.js" "$2" || exit $?
