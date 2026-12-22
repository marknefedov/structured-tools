"""Public synthetic checks for the order audit and short-list marker."""
import unittest
from compare_display_order import audit, production_rows


class DisplayOrderTest(unittest.TestCase):
    def test_test_suffix(self):
        src = ("program.py:3-5 def paint():\n"
               "test_program.py:9-11 def test_paint(): [test]\n")
        self.assertEqual(production_rows(src), [("program.py", 3, 5)])

    def test_production_after_tests(self):
        with self.assertRaises(ValueError):
            production_rows("test.py:1-1 test [test]\na.py:1-1 f\n")

    def test_over_limit(self):
        with self.assertRaises(ValueError):
            production_rows("test.py:1-1 test [test]\n" * 6)


    def test_order_mismatch_with_same_members(self):
        old = "a.py: " + ", ".join(f"f{i} {i}" for i in range(1, 41)) + "\n"
        new = old.replace("f3 3, f4 4", "f4 4, f3 3")
        short = "".join(f"a.py:{i}-{i} def f{i}(): pass\n" for i in range(1, 31))
        def capture(data):
            return dict(exit=0, stdout=data, stderr="", seconds=0)
        row = audit([("a.py", "f4", 4, 4)], capture(new), capture(short),
                    capture(old), capture(short))
        self.assertEqual((row["prefix4"], row["reordered4"]), (0, 0))
        self.assertEqual((row["unchanged_scores"], row["unchanged_set40"]), (1, 1))
