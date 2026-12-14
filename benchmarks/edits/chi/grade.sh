#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || $1 != /* || ! -f $1/go.mod ]]; then
    echo "Usage: bash grade.sh ABSOLUTE_CHI_CHECKOUT_DIR" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
cd "$1"
overlay=$(mktemp)
trap 'rm -f "$overlay"' EXIT
# Go sees the external test as part of the checkout without writing into it.
python3 - "$here/allowed_methods_test.go" > "$overlay" <<'PY'
import json
import os
import sys

target = os.path.abspath("zz_external_m405_test.go")
print(json.dumps({"Replace": {target: sys.argv[1]}}))
PY
GOWORK=off go test -overlay="$overlay" -count=1 -run '^TestExternalM405' -v .
