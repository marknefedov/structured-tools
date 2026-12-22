"""Reconstruct two single-response alternatives to the pilot's early source reads.

Print original source only from the caller's pinned Git objects. No model or
structured-tools invocation. These are retrospective examples, not trial data.
"""
import argparse
from pathlib import Path
import subprocess as sp

from plan import DATA


def source(fixtures, name):
    head = DATA["repositories"][name]["sha"]

    def read(path):
        return sp.check_output(
            ["git", "-C", fixtures / name, "show", head + ":" + path]
        ).decode().splitlines()

    return read


def block(lines, path, start, end, title):
    assert 1 <= start <= end <= len(lines)
    print(f"{path}:{start}-{end}  {title}")
    for n in range(start, end + 1):
        print(f"{n}\t{lines[n - 1]}")


def b4(fixtures):
    read = source(fixtures, "cpython")
    path = "Lib/zipfile/__init__.py"
    rows = read(path)
    for begin, end, title in (
        (1903, 1936, "ZipFile.mkdir"),
        (1304, 1304, "ZipFile.__init__ · member index"),
        (1343, 1343, "ZipFile.__init__ · lock"),
        (1806, 1827, "ZipFile._writecheck"),
        (583, 593, "ZipInfo.is_dir"),
        (387, 422, "ZipInfo.__init__"),
        (446, 464, "ZipInfo.FileHeader · excerpt"),
    ):
        block(rows, path, begin, end, title)
    test = "Lib/test/test_zipfile/test_core.py"
    block(read(test), test, 2999, 3029, "TestWithDirectory.test_mkdir")


def b5(fixtures):
    path = "src/go/printer/nodes.go"
    rows = source(fixtures, "go")(path)
    block(rows, path, 94, 99, "exprListMode")
    block(rows, path, 116, 318, "printer.exprList · including leading comments and constant")
    sites = [(n, v.strip()) for n, v in enumerate(rows, 1) if "p.exprList(" in v]
    assert len(sites) == 12
    print(f"{path}  {len(sites)} call sites in this file")
    for n, text in sites:
        print(f"{n}\t{text}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("session", choices=["baseline-B4-1", "baseline-B5-1"])
    args = parser.parse_args()
    {"baseline-B4-1": b4, "baseline-B5-1": b5}[args.session](args.fixtures)
