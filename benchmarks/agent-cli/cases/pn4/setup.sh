set -eu
cd "$1"
python3 - <<'SEED'
from pathlib import Path
edits = [
    [
        "httpx/_multipart.py",
        "return len(headers) + len(to_bytes(self.file))",
        "return len(headers) + len(self.file)"
    ],
    [
        "httpx/_multipart.py",
        "if hasattr(self.file, \"seek\"):\n            try:\n                self.file.seek(0)\n            except io.UnsupportedOperation:\n                pass\n\n        chunk",
        "chunk"
    ],
    [
        "httpx/_multipart.py",
        "files.items() if isinstance(files, typing.Mapping) else files",
        "files.items() if isinstance(files, typing.Mapping) else dict(files).items()"
    ],
    [
        "httpx/_utils.py",
        "offset = stream.tell()\n            length = stream.seek(0, os.SEEK_END)\n            stream.seek(offset)",
        "length = stream.seek(0, os.SEEK_END)\n            stream.seek(0)"
    ]
]
for filename, before, after in edits:
    path = Path(filename)
    src = path.read_text()
    assert src.count(before) == 1, (path, before)
    path.write_text(src.replace(before, after))
SEED
