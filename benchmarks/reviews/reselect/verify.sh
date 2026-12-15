#!/usr/bin/env bash
# Four independent conditions, with no writes to the participant checkout.
set -euo pipefail
cd "$(dirname "$0")"
base=$PWD
source_dir=${1:?pass an absolute checkout path}
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
test "$(git -C "$source_dir" rev-parse HEAD)" = 8911ef76eece985ba425c3234ac0bdc903b9b0e5
git -C "$source_dir" diff --no-color --no-ext-diff --full-index --unified=0 | cmp - changes.patch
git -C "$source_dir" diff --cached --exit-code
test -z "$(git -C "$source_dir" ls-files --others --exclude-standard)"
tsc --version
node -v
for version in original changed types_only behavior_only; do
  echo "== $version =="
  mkdir "$work/$version"
  git -C "$source_dir" archive HEAD src tsconfig.json | tar -xf - -C "$work/$version"
  bash offline.sh "$work/$version"
  (
    cd "$work/$version"
    if test "$version" != original; then
      git init -q
      git apply --unidiff-zero "$base/changes.patch"
    fi
    if test "$version" = types_only; then
      sed -i 's/, getProbeOptions(memoizeOptions)/, ...getProbeOptions(memoizeOptions)/' src/devModeChecks/inputStabilityCheck.ts
    elif test "$version" = behavior_only; then
      sed -i 's/SelectorArguments = readonly unknown\[\]/SelectorArguments = readonly unknown[] | IArguments/' src/utils.ts
    fi
    status=0
    tsc --noEmit > diagnostics || status=$?
    cat diagnostics
    if test "$version" = types_only || test "$version" = changed; then
      test "$status" -ne 0
      test "$(grep -c 'error TS' diagnostics)" -eq 2
      for line in 477 483; do
        grep -Fq "src/createSelectorCreator.ts($line,15): error TS2345: Argument of type 'IArguments'" diagnostics
      done
    else
      test "$status" -eq 0
    fi
    tsc --noCheck --module commonjs --moduleResolution node --target es2021 --outDir out src/index.ts
    expected=0
    if test "$version" = behavior_only || test "$version" = changed; then expected=1; fi
    NODE_ENV=development node "$base/probe.cjs" "$PWD/out/index.js" "$expected"
  )
done
