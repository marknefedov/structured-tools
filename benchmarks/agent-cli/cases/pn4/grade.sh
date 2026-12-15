set -eu
tests="$(cd "$(dirname "$0")" && pwd)/checks.py" || exit 2
cd "$1" || exit 2
test -r "$tests" && test -r httpx/_multipart.py || exit 2
unset PYTHONOPTIMIZE
PYTHONPATH=. python3 -B "$tests"
