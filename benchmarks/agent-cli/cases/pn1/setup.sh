set -eu
cd "$1"
python3 - <<'SEED'
from pathlib import Path
edits = [
    [
        "src/click/core.py",
        "(token, *reversed(tokens[-need_n:]))",
        "(token, *tokens[-need_n:])"
    ],
    [
        "src/click/core.py",
        "rest.extend(reversed(tokens))\n                    tokens.clear()",
        "rest.extend(tokens)\n                    tokens.clear()"
    ],
    [
        "src/click/core.py",
        "rest.append(f\"{prefix}{''.join(unmatched)}\")",
        "rest.append(f\"{prefix}{''.join(sorted(unmatched))}\")"
    ],
    [
        "src/click/core.py",
        "need_n = sum(p.nargs for p in arg_params if p.nargs > 0)",
        "need_n = len(arg_params)"
    ]
]
for filename, before, after in edits:
    path = Path(filename)
    src = path.read_text()
    assert src.count(before) == 1, (path, before)
    path.write_text(src.replace(before, after))
SEED
