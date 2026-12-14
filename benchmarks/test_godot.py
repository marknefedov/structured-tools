"""Negative controls for the Godot scorer. No checkout or server required."""

import tempfile
import unittest
from pathlib import Path

from godot import AXES, HEADER, SOURCE, score, score_rename


class GraderTests(unittest.TestCase):
    def test_equal_counts_can_hide_a_miss(self):
        keys = {"axis": "Box::axis"}
        truth = {"axis": {"file.cpp": [2, 3]}}
        row = {"Box::axis": {"calls": {"file.cpp": [2, 3]}}}
        self.assertTrue(score(truth, keys, row, {})["exact"])
        row["Box::axis"]["calls"]["file.cpp"] = [2, 4]
        hints = {
            "possible": {"Box::axis": ["file.cpp:3 a.axis()", "file.cpp:5 b.axis()"]}
        }
        hints["check"] = {"Box::axis": ["file.cpp:4 bind(axis)"]}
        result = score(truth, keys, row, hints)
        self.assertFalse(result["exact"])
        self.assertEqual(result["found"], 1)
        self.assertEqual(result["missing"], [("axis", "file.cpp", 3)])
        self.assertEqual(result["extra"], [("axis", "file.cpp", 4)])
        self.assertEqual(result["suggested_missing"], 1)
        self.assertEqual(result["flagged_extra"], 1)
        self.assertEqual(result["other_checks"], [])
        self.assertEqual(result["other_suggestions"], [("axis", "file.cpp", 5)])
        self.assertFalse(score(truth, keys, {}, hints)["exact"])

    def test_distinct_calls_on_one_line(self):
        keys = {"axis": "axis"}
        truth = {"axis": {"file.cpp": [2, 2, 3]}}
        row = {"axis": {"calls": {"file.cpp": [2, 3]}}}
        result = score(truth, keys, row, {})
        self.assertEqual(result["found"], 2)
        self.assertEqual(result["matched_positions"], 2)
        self.assertFalse(result["exact"])
        duplicate = {"axis": {"calls": {"file.cpp": [2, 2, 3]}}}
        self.assertFalse(score(truth, keys, duplicate, {})["exact"])
        row["axis"]["multiple"] = {"file.cpp": {"2": 2}}
        self.assertTrue(score(truth, keys, row, {})["exact"])
        row["axis"]["multiple"] = {"file.cpp": {"3": 2}}
        self.assertFalse(score(truth, keys, row, {})["exact"])
        row["axis"]["multiple"] = {"file.cpp": {"2": 2, "99": 2}}
        self.assertFalse(score(truth, keys, row, {})["exact"])

    def test_rename_checks_spans_text_and_multiplicity(self):
        name = "get_longest_axis_index"
        sites = {
            **AXES[name],
            SOURCE: [291],
            HEADER: [97],
            "core/variant/variant_call.cpp": [2537],
        }
        changes = []
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path, lines in sites.items():
                file = root / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(("🧪 " + name + "()\n") * max(lines), encoding="utf-8")
                edits = [
                    {
                        "range": {
                            "start": {"line": n - 1, "character": 3},
                            "end": {"line": n - 1, "character": 3 + len(name)},
                        },
                        "newText": "axis",
                    }
                    for n in lines
                ]
                changes.append({"textDocument": {"uri": file.as_uri()}, "edits": edits})

            def grade():
                return score_rename(
                    root, name, "axis", {"documentChanges": changes}, {}
                )

            self.assertTrue(grade()["exact"])
            self.assertEqual(grade()["found"], 16)
            edits = changes[-1]["edits"]
            edits.append(edits[0])
            self.assertFalse(grade()["exact"])
            edits.pop()
            edits[0]["newText"] = "other"
            self.assertFalse(grade()["exact"])
            edits[0]["newText"] = "axis"
            edits[0]["range"]["start"]["character"] = 2
            result = grade()
            self.assertEqual(result["found"], 15)
            self.assertEqual(len(result["extra"]), 1)
            self.assertEqual(len(result["missing"]), 1)
