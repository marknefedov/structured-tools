set -eu
tests="$(cd "$(dirname "$0")" && pwd)/checks.py" || exit 2
cd "$1" || exit 2
test -r "$tests" && test -r src/click/core.py || exit 2
unset PYTHONOPTIMIZE
PYTHONPATH=src python3 -B "$tests"
