"""Synthetic output only. No private queries or keys."""
import unittest

from score_grouped import displayed, score


class Grouped(unittest.TestCase):
    def test_sections(self):
        text = ("a.py: X.y 12-15, Y 17\nb.py: f 2-6\n"
                "tests:\ntests/test_b.py: test_f 4-5\n")
        self.assertEqual(displayed(text), [("a.py", 12, 15), ("a.py", 17, 17), ("b.py", 2, 6)])
        self.assertEqual(displayed("a.py: x 1\n(st show -s NAME... prints any of these)\n"
                                   "a.py:1-1 x\nx = 2\n"), [("a.py", 1, 1)])

    def test_order_and_test_boundary(self):
        paths = ["a.py", "b.py"]
        grouped = "".join(f"{p}: " + ", ".join(f"f{i} {i}" for i in range(1, 21)) + "\n"
                          for p in paths)
        lines = "".join(f"{p}:{i}-{i} def f{i}(): pass\n"
                        for i in range(1, 16) for p in paths) + "test_a.py:1-2 test\n"
        def capture(data):
            return dict(exit=0, stdout=data, stderr="", seconds=0)
        targets = [("b.py", "f1", 1, 1)]
        row = score(targets, capture(grouped), capture(lines))
        self.assertEqual((row["hits4"], row["hits16"], row["hits40"], row["first"]),
                         (0, 0, 1, 21))
        self.assertEqual((row["ranked4"], row["ranked16"]), (1, 1))
        with self.assertRaises(ValueError):
            score(targets, capture(grouped), capture(lines.replace("b.py:", "z.py:")))

    def test_bad_output(self):
        for text in ("bad row", "a.py: f", "a.py: a 1-3, b"):
            with self.assertRaises(ValueError):
                displayed(text)
