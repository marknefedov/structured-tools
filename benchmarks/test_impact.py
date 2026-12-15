"""Negative controls for saved answers. No language server or checkout needed."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).parent / "impact"


class ImpactTests(unittest.TestCase):
    def grade(self, case, answer, expected):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "answer.json")
            path.write_text(answer, encoding="utf-8")
            p = subprocess.run(
                [sys.executable, HERE / "run.py", case, "--answer", path],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(p.returncode, expected, p.stdout + p.stderr)

    def test_keys_and_duplicate_positions(self):
        for path in HERE.glob("*/expected.json"):
            self.grade(path.parent.name, path.read_text(), 0)
        data = json.loads((HERE / "apd-cmp/expected.json").read_text())
        lines = data["BigInt.Cmp"]["bigint_test.go"]
        lines.remove(1222)
        self.grade("apd-cmp", json.dumps(data), 1)
        lines.append(1222)
        self.grade("apd-cmp", json.dumps(data), 1)

    def test_duplicate_keys_and_callback_classification(self):
        answer = (HERE / "text-span/expected.json").read_text()
        self.grade("text-span", '{"other":{},' + answer.lstrip()[1:], 1)
        data = json.loads(answer)
        path, lines = data["other"].popitem()
        data["call_like"][path] = sorted(lines + data["call_like"][path])
        self.grade("text-span", json.dumps(data), 1)

    def test_answer_types(self):
        data = json.loads((HERE / "kubernetes-state/expected.json").read_text())
        self.assertEqual(data[1], 0)
        data[1] = False
        self.grade("kubernetes-state", json.dumps(data), 1)
