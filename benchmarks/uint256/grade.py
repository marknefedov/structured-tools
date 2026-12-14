"""Grade a saved answer without executing any commands from the answer."""

import argparse
import json
from collections import Counter
from pathlib import Path


def unique_object(entries):
    result = {}
    for key, value in entries:
        if key in result:
            raise ValueError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def parse(raw):
    obj = json.loads(raw, object_pairs_hook=unique_object)
    if type(obj) is not dict or set(obj) != {"Add", "Mul", "Lsh", "Uint64"}:
        raise ValueError("expected exactly Add, Mul, Lsh and Uint64")
    for groups in obj.values():
        if type(groups) is not dict or set(groups) != {"calls", "other"}:
            raise ValueError("each method needs exactly calls and other")
        for files in groups.values():
            if type(files) is not dict:
                raise ValueError("expected an object keyed by filename")
            for name, lines in files.items():
                if not name or type(lines) is not list or not lines:
                    raise ValueError("expected a filename and a nonempty array")
                if not all(type(n) is int and n > 0 for n in lines):
                    raise ValueError("expected positive integer lines")
    return obj


def sites(answer):
    return Counter(
        (method, kind, file, line)
        for method, groups in answer.items()
        for kind, files in groups.items()
        for file, lines in files.items()
        for line in lines
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("answer", type=Path)
    args = parser.parse_args()
    expected = parse(Path(__file__).with_name("expected.json").read_bytes())
    try:
        submitted = parse(args.answer.read_bytes())
    except (ValueError, RecursionError, OSError) as exc:
        print(f"FAIL {exc}")
        return 1
    want, got = sites(expected), sites(submitted)
    missing = sum((want - got).values())
    extra = sum((got - want).values())
    matched = sum((want & got).values())
    passed = expected == submitted
    status = "PASS" if passed else "FAIL"
    print(
        f"{status} matched={matched}/{sum(want.values())} missing={missing} extra={extra}"
    )
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
