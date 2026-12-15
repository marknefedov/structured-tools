"""Generate an identity-based exact migration key on a pristine pinned checkout."""
import collections
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

base = Path(__file__).resolve().parent
repo = Path(sys.argv[1]).resolve()
mapping = {"BigInt.Sign": "Polarity", "Decimal.Sign": "Signum", "BigInt.QuoRem": "DivideRem"}
with tempfile.TemporaryDirectory() as work:
    binary = Path(work) / 'symbols'
    subprocess.run(['go', 'build', '-o', binary, base / 'symbols.go'], check=True)
    raw = json.loads(subprocess.check_output([binary, *mapping], cwd=repo))
entries = collections.defaultdict(list)
for target, new in mapping.items():
    old = target.split('.')[1]
    assert sum(site['Def'] for site in raw[target]) == 1
    for site in raw[target]:
        entries[site['File']].append([site['Line'], site['Col'], old, new, site['Def']])
key = {}
for path in sorted(entries):
    lines = (repo/path).read_bytes().splitlines(keepends=True)
    docs = []
    for line, col, old, new, decl in sorted(entries[path], reverse=True):
        before = lines[line-1]
        assert before[col-1:].startswith(old.encode())
        lines[line-1] = before[:col-1] + new.encode() + before[col-1+len(old):]
        if decl:
            i = line-1
            while i and lines[i-1].startswith(b'//'):
                i -= 1
            assert lines[i].startswith(b'// ' + old.encode() + b' ')
            docs.append([i,old,new])
    key[path] = dict(sites=sorted(entries[path]), doc=docs, sha256=hashlib.sha256(b''.join(lines)).hexdigest())
(base/'positions.json').write_text(json.dumps(key,indent=2)+'\n')
