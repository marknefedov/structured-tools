"""Probe source display limits and compound-name ranking in an empty scratch repo."""
import argparse
import ast
from pathlib import Path
import re
import subprocess as sp


def probe(binary, root):
    root.mkdir(mode=0o700)
    sp.run(["git", "init", "-q"], cwd=root, check=True)

    def call(*args):
        p = sp.run([binary, *args], cwd=root, capture_output=True, text=True,
                   check=True, timeout=30)
        if p.stderr:
            raise ValueError(p.stderr)
        return p.stdout.splitlines()

    cases = [(180, "narrow"), (181, "wider"), (260, "violet"),
             (261, "orange"), (420, "purple"), (421, "indigo")]
    source = "".join(f"def {name}(v):\n" + "    v += 1\n" * (n - 2) + "    return v\n\n"
                     for n, name in cases)
    (root / "spans.py").write_text(source)
    lines = source.splitlines()
    print("AST length, lines from show -s, lines from find")
    for node in ast.parse(source).body:
        first, last = node.lineno, node.end_lineno
        counts = []
        for args in (["show", "-s"], ["find"]):
            result = call(*args, node.name)
            if not result[0].startswith(f"spans.py:{first}-{last} "):
                raise ValueError(result[0])
            nums = []
            for line in result:
                if re.match(r"^\d+\t", line):
                    num, text = line.split("\t", 1)
                    n = int(num)
                    if not first <= n <= last or text != lines[n - 1]:
                        raise ValueError(f"source mismatch on {n}")
                    nums.append(n)
            if not nums or nums != sorted(set(nums)):
                raise ValueError("expected ordered source lines")
            counts.append(len(nums))
        print(last - first + 1, *counts)

    exact, other = "compile_widget_index", "compileWidgetIndex"
    queries = [exact, f"compile widget {exact}", f"compile_widget {exact}",
               f"{exact} compile_widget"]
    for folder, order in (("one", [other, exact]), ("two", [exact, other])):
        sub = root / folder
        sub.mkdir()
        source = "\n".join(f"def {name}():\n    return 0\n" for name in order)
        (sub / "methods.py").write_text(source)
        known = {(n.lineno, n.end_lineno): n.name for n in ast.parse(source).body}
        for q in queries:
            results = call("find", "-l", "--within", folder, q)
            positions = []
            for line in results:
                span = re.fullmatch(r".*methods\.py:(\d+)-(\d+) .*", line)
                if not span:
                    raise ValueError(line)
                positions.append(known[tuple(map(int, span.groups()))])
            if sorted(positions) != sorted(order):
                raise ValueError(positions)
            print("source first", order[0], "query", repr(q), "exact rank",
                  positions.index(exact) + 1)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("new_scratch_directory", type=Path)
    args = p.parse_args()
    probe(args.binary.resolve(), args.new_scratch_directory)
