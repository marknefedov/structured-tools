#!/usr/bin/env bash
set -eu
cd "$1"
python3 -B - <<'PY'
from pathlib import Path
src=Path('src/vanilla.ts')
s=src.read_text()
assert s.count('listeners.forEach(')==1
src.write_text(s.replace('listeners.forEach(', 'Array.from(listeners).forEach('))
src=Path('src/middleware/subscribeWithSelector.ts')
s=src.read_text()
old="""          if (!equalityFn(currentSlice, nextSlice)) {
            const previousSlice = currentSlice
            optListener((currentSlice = nextSlice), previousSlice)
          }"""
new="""          if (!equalityFn(nextSlice, currentSlice)) {
            const previousSlice = currentSlice
            optListener(nextSlice, previousSlice)
          }
          currentSlice = nextSlice"""
assert s.count(old)==1
src.write_text(s.replace(old,new))
PY
