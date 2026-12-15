#!/bin/bash
set -eu
cd "$1"
python3 - <<'PY'
from pathlib import Path
for name,changes in {
 "decimal.go":[("exp := int64(len(s) - i - 1)",'exp := int64(len(strings.TrimRight(s[i+1:], "0")))')],
 "format.go":[("d.Exponent >= lowestZeroNegativeCoefficientCockroach", "d.Exponent > lowestZeroNegativeCoefficientCockroach"), ("adj >= adjExponentLimit","adj > adjExponentLimit"), ("if adj < 0 {", "if adj <= 0 {")]
}.items():
 p=Path(name)
 s=p.read_text()
 for old,new in changes:
  assert s.count(old)==1
  s=s.replace(old,new)
 p.write_text(s)
PY
