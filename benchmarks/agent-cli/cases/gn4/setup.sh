#!/bin/bash
set -eu
cd "$1"
python3 - <<'PY'
from pathlib import Path
p=Path("middleware/compress.go")
s=p.read_text()
for old,new in [
 ('accepted := h.Values("Accept-Encoding")','accepted := []string{h.Get("Accept-Encoding")}'),
 ('return exactAccepted || (aliasAccepted && !aliasRefused)','return (exactAccepted || aliasAccepted) && !aliasRefused'),
 ('len(fraction) > 3','len(fraction) > 4'),
 ('cw.Header().Add("Vary", "Accept-Encoding")','cw.Header().Set("Vary", "Accept-Encoding")'),
]:
 assert s.count(old)==1
 s=s.replace(old,new)
p.write_text(s)
PY
