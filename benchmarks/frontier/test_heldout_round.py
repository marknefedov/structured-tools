"""Synthetic and independent exhaustive checks for the new trial."""
from fractions import Fraction
from itertools import combinations, product
import unittest

from heldout_round import audit, BUILD, exact


def records():
    rows = []
    for t in range(6):
        for arm in ("with", "without"):
            for i in range(2):
                rows.append(dict(task=str(t), order=str(len(rows) + 1), arm=arm,
                                 build=BUILD if arm == "with" else "-",
                                 tokens=str(80 + t + i + 20 * (arm == "without")),
                                 calls="4", seconds="7.5", st_calls="0", note="",
                                 **{"pass": "1"}))
    return rows


class HeldoutTest(unittest.TestCase):
    def test_strong_effect_and_all_ties(self):
        r = exact([(10, 10, 20, 20)] * 6)
        self.assertEqual((r["extreme"], r["assignments"]), (2, 46656))
        self.assertEqual(r["percent"], -50)
        self.assertEqual(exact([(7, 7, 7, 7)] * 6)["p_two_sided"], 1)

    def test_independent_exhaustion(self):
        groups = [(2, 2, 3, 5), (9, 6, 8, 3), (10, 13, 11, 12),
                  (2, 3, 2, 8), (6, 9, 4, 3), (0, 1, 0, 3)]
        observed = sum(Fraction(sum(r[:2]) - sum(r[2:]), 2) for r in groups)
        assignments = []
        for row in groups:
            options = []
            for chosen in combinations(range(4), 2):
                a = sum(Fraction(row[i], 2) for i in chosen)
                b = sum(Fraction(row[i], 2) for i in range(4) if i not in chosen)
                options.append(a - b)
            assignments.append(options)
        count = sum(abs(sum(choice)) >= abs(observed) for choice in product(*assignments))
        self.assertEqual(exact(groups)["extreme"], count)

    def test_nonuser_failure_and_missing(self):
        rows = records()
        rows[0].update(tokens="unknown", note="interrupted", **{"pass": "0"})
        result = audit(rows)
        self.assertEqual(result["comparisons"]["tokens"]["missing_orders"], ["1"])
        self.assertEqual(result["arms"]["with"]["attempts"], 12)
        self.assertEqual(result["arms"]["with"]["outcomes"]["0"], 1)
        self.assertEqual(result["arms"]["with"]["adoption"]["unused"], 12)
        self.assertEqual(result["comparisons"]["calls"]["p_two_sided"], 1)

    def test_balance_and_build(self):
        with self.assertRaises(ValueError):
            audit(records()[:-1])
        rows = records()
        rows[0]["build"] = "-"
        with self.assertRaises(ValueError):
            audit(rows)

    def test_fractional_seconds(self):
        r = exact([(Fraction("0.1"), Fraction("0.2"), Fraction("0.4"), Fraction("0.5"))] * 6)
        self.assertEqual(r["extreme"], 2)
        self.assertAlmostEqual(r["mean_difference"], -0.3)
