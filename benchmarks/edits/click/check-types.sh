#!/usr/bin/env bash
# Optional follow-up. Run both upstream typing checks even if the first fails.
set -euo pipefail

if [[ $# != 1 || $1 != /* || ! -f $1/src/click/__init__.py ]]; then
    echo "Usage: bash check-types.sh ABSOLUTE_CLICK_CHECKOUT_DIR" >&2
    exit 2
fi
cd "$1"
export PYTHONPATH=src PYTHONDONTWRITEBYTECODE=1
status=0
python -m mypy --cache-dir=/dev/null || status=1
pyright --pythonpath "$(command -v python)" --ignoreexternal --verifytypes click || status=1

# Report runtime metadata separately from the static checks.
python - <<'PY'
from typing import get_type_hints

from click.types import Choice, ChoiceInfoDict

print("Declared required keys", sorted(ChoiceInfoDict.__required_keys__))
print("Declared optional keys", sorted(ChoiceInfoDict.__optional_keys__))
print("Keys without descriptions", sorted(Choice(["value"]).to_info_dict()))
try:
    print("Resolved annotations", get_type_hints(ChoiceInfoDict))
except NameError as error:
    print("Unresolved annotation", error)
PY
exit "$status"
