"""Format and scoring checks using synthetic declarations only."""
import unittest

from score_retrieval import rankings, score


class RetrievalTest(unittest.TestCase):
    def grade(self, output, status=0, lines=False):
        result = dict(exit=status, stdout=output, lines=lines, stderr="", seconds=0)
        return score([("m.py", "C.f", 3, 5)], result)

    def test_only_exact_declarations_before_tests(self):
        output = ("m.py:1-5 C\n1\tclass C:\n…\n3\t    def f(self):\n"
                  "4\t        # m.py:3-5 C.f\nother.py:3-5 C.f\n"
                  "tests:\n  m.py:3-5 def f(self):\n")
        row = self.grade(output)
        self.assertEqual((row["ranks"], row["file4"], row["hits16"]), (2, 1, 0))

    def test_duplicates_consume_ranks(self):
        output = "m.py:1-5 C\n" * 4 + "also:\n" + "  m.py:3-5 def f(self):\n" * 2
        row = self.grade(output)
        self.assertEqual((row["first"], row["hits4"], row["hits16"]), (5, 0, 1))

    def test_last_rank_counts(self):
        output = ("a.py:1-2 g\n" * 4 + "also:\n" +
                  "  a.py:1-2 def g():\n" * 11 + "  m.py:3-5 def f(self):\n")
        self.assertEqual(self.grade(output)["first"], 16)

    def test_empty_and_failed_responses(self):
        self.assertEqual(self.grade("")["hits16"], 0)
        self.assertEqual(self.grade("m.py:3-5 C.f\n", 124)["hits16"], 0)

    def test_listing_uses_only_first_sixteen_production_ranks(self):
        filler = "a.py:1-2 def g():\n"
        hit = "m.py:3-5 def f(self):\n"
        row = self.grade(filler * 15 + hit + filler * 14, lines=True)
        self.assertEqual((row["first"], row["ranks"]), (16, 16))
        row = self.grade(filler * 16 + hit + filler * 13, lines=True)
        self.assertEqual((row["hits16"], row["first"]), (0, ""))
        self.assertEqual(self.grade(filler + "tests:\n" + hit, lines=True)["hits16"], 0)

    def test_listing_rejects_numbered_source(self):
        with self.assertRaises(ValueError):
            self.grade("m.py:3-5 C.f\n3\tdef f():\n", lines=True)

    def test_reject_format_change(self):
        with self.assertRaises(ValueError):
            rankings("unrecognized report\n")


if __name__ == "__main__":
    unittest.main()
