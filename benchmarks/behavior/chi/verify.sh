#!/usr/bin/env bash
set -eu
base=$(cd "$(dirname "$0")" && pwd) || exit 2
out=$(mktemp -d) || exit 2
trap 'rm -rf -- "$out"' EXIT
cd "$1" || exit 2
export GOWORK=off GOPROXY=off GOTOOLCHAIN=local
go build -o "$out/probe" "$base/probe.go" || exit 2
"$out/probe" "$2"
