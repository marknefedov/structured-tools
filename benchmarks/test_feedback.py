"""Regression tests for caller feedback checks, without a language server."""

import tempfile
import unittest
from pathlib import Path

from feedback import CASES, caller_feedback_ok, caller_fixture, exercise_caller


class CallerFeedbackTests(unittest.TestCase):
    def test_repair_needs_complete_clean_reports(self):
        feedback = {"checked": 1, "check_callers": True, "callers": {"checked": 1}}

        def clean(reply):
            return caller_feedback_ok(reply, ["use.go"], broken=False)

        self.assertTrue(clean(feedback))
        self.assertFalse(clean(dict(feedback, checked=0)))
        self.assertFalse(clean(dict(feedback, check_callers=False)))
        for extra in (
            {"unchecked": 1},
            {"new": ["other.go:5 error unrelated"]},
            {"current": ["use.go:2 error unconfirmed"]},
        ):
            with self.subTest(extra=extra):
                self.assertFalse(clean(dict(feedback, callers={"checked": 1, **extra})))

    def test_each_sampled_caller_needs_an_error(self):
        paths = ["use.go", "use2.go", "use3.go"]
        errors = [f"{p}:2 error missing argument" for p in paths]
        callers = {"checked": 2, "new": errors[:2]}
        feedback = {"checked": 1, "check_callers": True, "callers": callers}
        self.assertTrue(caller_feedback_ok(feedback, paths[:2], broken=True))
        self.assertFalse(caller_feedback_ok(feedback, paths, broken=True))
        callers["unchecked"] = 1
        self.assertTrue(caller_feedback_ok(feedback, paths, broken=True))
        self.assertFalse(caller_feedback_ok(feedback, paths[:2], broken=True))
        for wrong in (errors[:1] * 2, errors[1:], errors):
            callers["new"] = wrong
            self.assertFalse(caller_feedback_ok(feedback, paths, broken=True))

    def test_alternating_modes_and_clean_repair(self):
        _, path, _, _, header, body = CASES["go"]
        modes = []
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            paths = caller_fixture(root, "go", 3)[1]
            file = root / path
            file.write_text(header + body + "\n")

            def call(tool, **args):
                if tool == "diagnostics":
                    return []
                if tool == "references":
                    return {"call_like": {p: [2] for p in paths}}
                if tool == "read_symbol":
                    return {"source": body}
                self.assertEqual(tool, "replace_symbol_body")
                enabled = args.get("feedback", True)
                modes.append(enabled)
                file.write_text(header + args["content"] + "\n")
                if not enabled:
                    return {"applied": True}
                callers = {"checked": 2, "unchecked": 1}
                if args["content"] != body:
                    callers["new"] = [f"{p}:2 error missing y" for p in paths[:2]]
                feedback = {"checked": 1, "check_callers": True, "callers": callers}
                return {"applied": True, "feedback": feedback}

            times = exercise_caller(call, "go", root, file, 2, paths)
            self.assertEqual(modes, [True] * 2 + [False] * 4 + [True] * 2)
            self.assertEqual([len(times[k]) for k in (False, True)], [4, 4])
            self.assertEqual(file.read_text(), header + body + "\n")
