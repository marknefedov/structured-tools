"""Synthetic checks of the frozen round audit. No model or task data required."""
import unittest

from frozen_round import audit, BUILD, exact, PHASES


def rows():
    return [dict(task=str(t), phase=p, order=str(i * 6 + t), outcome="pass",
                 build={"development": "dev", "frozen": BUILD}.get(p, "-"),
                 tokens=str([12, 9999, 8, 10][i]), calls="1", interruption="no",
                 seconds="1.0", used="0") for i, p in enumerate(PHASES) for t in range(6)]


class FrozenRound(unittest.TestCase):
    def test_equal_values_keep_multiplicity(self):
        result = exact([(7, 7, 7)] * 6)
        self.assertEqual((result["extreme"], result["assignments"]), (729, 729))

    def test_signed_contrasts(self):
        # Three choices of treatment give contrasts -4, -1, +5.
        result = exact([(0, 1, 3)])
        self.assertEqual(result["mean_difference"], -2)
        self.assertEqual(result["extreme"], 2)
        self.assertEqual(result["percent"], -100)

    def test_late_and_both(self):
        data = rows()
        data[12]["outcome"] = "fail"
        data[12]["used"] = "0"
        data[12]["interruption"] = "yes"
        result = audit(data)
        self.assertEqual(result["phases"]["frozen"]["outcome"]["fail"], 1)
        both = result["comparisons"]["tokens"]["both"]
        late = result["comparisons"]["tokens"]["late_only"]
        self.assertEqual((both["mean_difference"], both["extreme"]), (-3, 2))
        self.assertEqual((late["mean_difference"], late["extreme"], late["assignments"]),
                         (-2, 2, 64))
        self.assertEqual(result["comparisons"]["calls"]["both"]["p_two_sided"], 1)

    def test_incomplete_or_duplicate(self):
        for bad in (rows()[:-1], rows() + rows()[:1]):
            with self.assertRaises(ValueError):
                audit(bad)

    def test_bad_build_and_rounded_values(self):
        for field, value in (("build", "dev"), ("tokens", "1k"), ("calls", "")):
            data = rows()
            data[12][field] = value
            with self.assertRaises(ValueError):
                audit(data)


if __name__ == "__main__":
    unittest.main()
