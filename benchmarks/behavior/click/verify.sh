#!/usr/bin/env bash
# 0 preserved, 1 demonstrated regression, 2 invalid checkout or probe failure.
set -eu
status=0
python3 -IB "$(dirname "$0")/probe.py" "$1" "$2" || status=$?
case $status in
    0) exit 0 ;;
    42) exit 1 ;;
    *) exit 2 ;;
esac
