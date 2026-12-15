#!/bin/bash
set -u
here=$(cd "$(dirname "$0")" && pwd) || exit 2
cd "$1" || exit 2
export CANDIDATE_DIR="$PWD"
command -v go >/dev/null && test -f go.mod && test -f "$here/behavior.go" || exit 2
work=$(mktemp -d) || exit 2
trap 'rm -rf "$work"' EXIT
cp "$here/behavior.go" "$work/behavior_test.go" || exit 2
GOWORK=off GOPROXY=off go test -count=1 -timeout=15s "$work/behavior_test.go" || exit 1
