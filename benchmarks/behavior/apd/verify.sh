#!/usr/bin/env bash
# Exit 1 is reserved for a failed behavior check.
set -u
base=$(cd "$(dirname "$0")" && pwd) || exit 2
tmp=$(mktemp -d) || exit 2
trap 'rm -rf -- "$tmp"' EXIT
cd "${1:?missing checkout}" || exit 2
export GOTOOLCHAIN=local GOWORK=off GOPROXY=off
go build -o "$tmp/probe" "$base/probe.go" || exit 2
"$tmp/probe" "${2:?missing case}"
