#!/usr/bin/env bash
# Run from any directory with Go, Git and GNU sed available.
set -euo pipefail
cd "$(dirname "$0")"
base=$PWD
source_dir=${1:?pass an absolute checkout path}
sha=db9d1d0073d27a0a2d9a8c1bc52aa0af4374d265
export GOPROXY=off GOWORK=off GOTOOLCHAIN=local GOSUMDB=off
go version
test "$(git -C "$source_dir" rev-parse HEAD)" = "$sha"
git -C "$source_dir" diff --cached --quiet
git -C "$source_dir" diff --check
git -C "$source_dir" diff --no-color --no-ext-diff --full-index --unified=0 | cmp - changes.patch
test -z "$(git -C "$source_dir" ls-files --others --exclude-standard)"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
git -C "$source_dir" archive "$sha" | tar -xf - -C "$work"
cd "$work"
echo '1. Original package and tests'
go build ./...
go test -count=1 ./...
cp "$base/invariant_test.go" .
go test -count=1 -v -run '^TestReviewHeaderValues$' ./...
echo '2. Unmodified review patch'
git apply --unidiff-zero "$base/changes.patch"
if go build ./... >build.log 2>&1; then
    echo 'Unexpected build success' >&2
    exit 1
fi
cat build.log
grep -qF 'route.go:816:12: cannot use ... in call to non-variadic mapFromPairsToString' build.log
test "$(grep -c '^\./' build.log)" -eq 1
echo '3. Only adapt the forgotten caller'
sed -i '816s/mapFromPairsToString(pairs\.\.\.)/mapFromPairsToString(pairs)/' route.go
go build ./...
go test -count=1 -skip '^TestReviewHeaderValues$' ./...
if go test -count=1 -v -run '^TestReviewHeaderValues$' ./... >headers.log 2>&1; then
    echo 'Expected a failing repeated-header case' >&2
    exit 1
fi
cat headers.log
grep -qF 'Match returned false, want true' headers.log
grep -qF -- '--- FAIL: TestReviewHeaderValues/literal_later' headers.log
test "$(grep -c -- '--- FAIL: TestReviewHeaderValues/' headers.log)" -eq 1
test "$(grep -c -- '--- PASS: TestReviewHeaderValues/' headers.log)" -eq 5
echo '4. Also restore exact matching against all header values'
sed -i '624s/headers.Get(key) != want/!matchInArray(headers.Values(key), want)/' mux.go
go build ./...
go test -count=1 ./...
echo 'Both regressions reproduced independently. Both repairs passed.'
