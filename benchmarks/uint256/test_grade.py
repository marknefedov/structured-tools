"""Regression tests for the frozen uint256 grader."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXPECTED = (HERE / "expected.json").read_text(encoding="utf-8")


class GradeTests(unittest.TestCase):
    def grade(self, answer, expected_status=1):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "answer.json"
            text = answer if isinstance(answer, str) else json.dumps(answer)
            path.write_text(text, encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(HERE / "grade.py"), str(path)],
                check=False,
                text=True,
                capture_output=True,
            )
        self.assertEqual(result.returncode, expected_status, result)
        self.assertTrue(result.stdout.startswith("FAIL" if expected_status else "PASS"))
        return result.stdout

    def test_exact_key_ignores_object_order(self):
        obj = json.loads(EXPECTED)
        text = json.dumps(dict(reversed(list(obj.items()))), indent=2)
        self.assertIn("matched=87/87", self.grade(text, 0))

    def test_same_line_multiplicity(self):
        obj = json.loads(EXPECTED)
        obj["Add"]["calls"]["binary_test.go"].pop()
        self.assertIn("missing=1 extra=0", self.grade(obj))

    def test_non_call_counted_as_call(self):
        obj = json.loads(EXPECTED)
        obj["Mul"]["calls"].update(obj["Mul"]["other"])
        obj["Mul"]["other"] = {}
        self.assertIn("missing=1 extra=1", self.grade(obj))

    def test_wrong_order_fails_with_identical_site_counts(self):
        obj = json.loads(EXPECTED)
        obj["Lsh"]["calls"]["conversion_test.go"].reverse()
        self.assertIn("missing=0 extra=0", self.grade(obj))

    def test_invalid_line_numbers_and_empty_entries(self):
        for bad in ([True], [35.0], [0], [-1], ["35"], []):
            with self.subTest(bad=bad):
                obj = json.loads(EXPECTED)
                obj["Add"]["other"]["binary_test.go"] = bad
                self.grade(obj)

    def test_duplicate_keys_and_extra_fields(self):
        obj = json.loads(EXPECTED)
        duplicate = EXPECTED.replace('"other":', '"other":{},"other":', 1)
        self.assertIn("duplicate JSON key", self.grade(duplicate))
        obj["Add"]["ignored"] = {}
        self.grade(obj)


if __name__ == "__main__":
    unittest.main()
