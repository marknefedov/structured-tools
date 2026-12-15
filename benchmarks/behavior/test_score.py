"""Regression tests for the saved trial summary."""

import unittest
from unittest.mock import Mock

import score
import suite


class ScoreTests(unittest.TestCase):
    def setUp(self):
        self.answers = score.read(suite.HERE / "answers.json")
        self.rows = (suite.HERE / "trials.csv").read_text(encoding="utf-8").splitlines()

    def test_adoption_is_per_run(self):
        totals = score.summarize(self.answers, self.rows)
        self.assertEqual(len(totals), 7)
        self.assertEqual(totals["review", "automatic"]["auto_calls"], 50)
        self.assertEqual(totals["review", "automatic"]["adopted"], 0)
        self.assertEqual(totals["audit", "listed"]["manual_calls"], 2)
        self.assertEqual(totals["audit", "listed"]["adopted"], 1)

    def test_missed_and_extra(self):
        answers = self.answers["apd-1-shell"]
        answers["1"], answers["2"] = None, "false alarm"
        scores = score.verdicts(self.answers)
        self.assertEqual(scores["review", "apd", "1", "shell"], (3, 2, 1, 1))
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            score.summarize(self.answers, self.rows)

    def test_bad_answers(self):
        file = Mock()
        file.read_text.return_value = '{"batch":{"1":null,"1":"bug"}}'
        with self.assertRaisesRegex(ValueError, "duplicate"):
            score.read(file)
        del self.answers["apd-1-shell"]["1"]
        with self.assertRaises(ValueError):
            score.summarize(self.answers, self.rows)

    def test_invalid_trials(self):
        with self.assertRaisesRegex(ValueError, "missing"):
            score.summarize(self.answers, self.rows[:-1])
        with self.assertRaisesRegex(ValueError, "repeated"):
            score.summarize(self.answers, [*self.rows, self.rows[-1]])
        for key, bad in [
            ("total_tokens", "0"),
            ("command_seconds", "NaN"),
            ("manual_calls", "1"),
            ("arm", "typo"),
        ]:
            fields = self.rows[1].split(",")
            fields[score.COLUMNS.index(key)] = bad
            with self.subTest(key=key), self.assertRaises(ValueError):
                score.summarize(
                    self.answers, [self.rows[0], ",".join(fields), *self.rows[2:]]
                )


if __name__ == "__main__":
    unittest.main()
