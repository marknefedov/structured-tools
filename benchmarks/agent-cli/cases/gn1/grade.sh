#!/bin/bash
set -eu
here=$(cd "$(dirname "$0")" && pwd)
python3 -B "$here/check.py" "$1"
