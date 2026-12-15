#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || $1 != /* || ! -f $1/src/click/__init__.py ]]; then
    echo "Usage: bash grade.sh ABSOLUTE_CLICK_CHECKOUT_DIR" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
cd "$1"
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=src python -m pytest -q -p no:cacheprovider "$here/descriptions.py"
