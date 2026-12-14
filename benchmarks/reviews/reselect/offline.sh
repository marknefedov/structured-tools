#!/usr/bin/env bash
# The src-only tsconfig requests vitest types. No Vitest globals are used by src.
set -eu
mkdir -p "$1/node_modules/vitest"
printf '%s\n' 'declare const process: { env: { NODE_ENV?: string } }' > "$1/node_modules/vitest/globals.d.ts"
printf '%s\n' 'export {}' > "$1/node_modules/vitest/importMeta.d.ts"
