"""Normalize optional documentation renames, then check every byte."""
import hashlib
import json
from pathlib import Path
import sys
key = json.loads(Path(__file__).with_name('positions.json').read_bytes())
directory = Path(sys.argv[1])
for path, spec in key.items():
    lines = (directory/path).read_bytes().splitlines(keepends=True)
    for index, old, new in spec['doc']:
        if len(lines)>index and lines[index].startswith(b'// ' + new.encode() + b' '):
            lines[index] = lines[index].replace(new.encode(),old.encode(),1)
    if hashlib.sha256(b''.join(lines)).hexdigest() != spec['sha256']:
        raise SystemExit('Incorrect migration in '+path)
