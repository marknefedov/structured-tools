"""Generate public synthetic source for checking find display contracts."""
import argparse
import ast
from pathlib import Path
import subprocess as sp

from compare_display_order import production_rows
from score_grouped import displayed


def run(binary, root, *args):
    return sp.run([binary, "find", *args], cwd=root,
                  capture_output=True, text=True, timeout=60, check=True)


def probe(binary, root):
    root.mkdir()
    order = root / "order"
    order.mkdir()
    sp.run(["git", "init", "-q"], cwd=order, check=True)
    source = "".join(f'def {n}():\n    return "sunlight"\n\n'
                     for n in ("sunlight", "dawn", "noon", "dusk"))
    spans = set()
    for path in ("a.py", "b.py", "c.py"):
        (order / path).write_text(source)
        spans.update((path, n.lineno, n.end_lineno)
                     for n in ast.parse(source).body)
    mismatches = 0
    for query in ("sunlight", "sunlight dawn", "sunlight dawn noon"):
        main, short = run(binary, order, query), run(binary, order, "-l", query)
        a, b = displayed(main.stdout), production_rows(short.stdout)
        if main.stderr or short.stderr or set(a) != spans or set(b) != spans:
            raise ValueError("unexpected synthetic source results")
        mismatches += a[:4] != b[:4]
    print("first four mismatches", mismatches, "of 3")

    partial = root / "partial"
    partial.mkdir()
    sp.run(["git", "init", "-q"], cwd=partial, check=True)
    (partial / "sample.py").write_text("def probe_sunlight():\n    return 1\n")
    (partial / "test_sample.py").write_text("def test_sunlight():\n    assert probe_sunlight() == 1\n")
    with (partial / "giant.py").open("xb") as f:
        f.write(b"def more_sunlight():\n    return 3\n#")
        f.seek(32 * 1024 * 1024)
        f.write(b"\n")
    main, short = run(binary, partial, "sunlight"), run(binary, partial, "-l", "sunlight")
    print("partial warning in default and short",
          bool(main.stderr), bool(short.stderr))
    print("test marker", any(line.endswith(" [test]") for line in short.stdout.splitlines()))
    print("production short rows", len(production_rows(short.stdout)))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("new_scratch_directory", type=Path)
    args = p.parse_args()
    probe(args.binary.resolve(), args.new_scratch_directory.resolve())
