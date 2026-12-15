#!/usr/bin/env bash
set -eu
cd "$1"
python3 -B - <<'PY'
from pathlib import Path
src=Path('src/lruMemoize.ts')
s=src.read_text()
for old,new in [
    ('entries.unshift(entry)','entries.push(entry)'),
    ('const entry = currentEntries[i]','const entry = entries[i]'),
    ('resultsCount !== 0 && resultsCount--','resultsCount--'),
    ('if (resultEqualityCheck(entry.value, value)) {','if (resultEqualityCheck(value, entry.value)) {')
]:
    assert s.count(old)==1
    s=s.replace(old,new)
src.write_text(s)
PY
