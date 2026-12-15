"""Generate positions from a pristine pin with symbols.cjs and retain all source bytes."""
import json,subprocess
from pathlib import Path
from collections import defaultdict
files=defaultdict(list)
for path,line,col,old,new in json.loads(Path(__file__).with_name('positions.json').read_text()):
    files[path].append((line,col,old,new))
failed=[]
for path,rows in files.items():
    expected=subprocess.check_output(['git','show','HEAD:'+path]).decode().splitlines(keepends=True)
    for line,col,old,new in sorted(rows,reverse=True):
        s=expected[line-1]
        assert s[col-1:col-1+len(old)]==old
        expected[line-1]=s[:col-1]+new+s[col-1+len(old):]
    if Path(path).read_bytes()!=''.join(expected).encode():
        failed.append(path)
if failed:raise SystemExit('Incorrect edits: '+', '.join(failed))
