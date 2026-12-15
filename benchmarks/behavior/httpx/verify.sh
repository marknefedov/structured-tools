#!/usr/bin/env bash
# Run a single offline behavioral check against the supplied checkout.
set -u
base=$(cd "$(dirname "$0")" && pwd) || exit 2
cd "${1:?pass an absolute checkout path}" || exit 2
status=0
PYTHONPATH="$PWD" python3 -B "$base/probe.py" "${2:?pass a case index}" || status=$?
case $status in
    0) exit 0 ;;
    42) exit 1 ;; # explicit comparison failure
    *) exit 2 ;;
esac
