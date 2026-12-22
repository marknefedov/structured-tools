import unittest
from datetime import timedelta
from itertools import combinations

from django.utils.dateparse import parse_duration


class Durations(unittest.TestCase):
    def test_components(self):
        units = dict(D="days", H="hours", M="minutes", S="seconds")
        for width in range(1, 5):
            for parts in combinations(units, width):
                for sign in ("", "-", "+"):
                    for fraction in (".5", ",5", ""):
                        for index in range(width):
                            source = sign + "P"
                            value = {}
                            for i, suffix in enumerate(parts):
                                if suffix != "D" and "T" not in source:
                                    source += "T"
                                decimal = fraction if i == index else ""
                                source += str(i) + decimal + suffix
                                value[units[suffix]] = i + (0.5 if decimal else 0)
                            expected = timedelta(**value) * (-1 if sign == "-" else 1)
                            with self.subTest(source=source):
                                if fraction and index + 1 < width:
                                    self.assertIsNone(parse_duration(source))
                                else:
                                    self.assertEqual(parse_duration(source), expected)

    def test_bad_inputs(self):
        for text in ("P", "PT", "P1DT", "P0DT", "P1.5DT", "P1H", "P1W",
                     "PT1M2H", "PT1.0M0S", "PT3S\n", "P0D\r\n", "P1DT2M ",
                     "PT.2S", "P3..3D", "PT3,4,5S", "PT2S2S"):
            for sign in ("", "+", "-"):
                with self.subTest(text=sign + text):
                    self.assertIsNone(parse_duration(sign + text))

    def test_legacy_and_precision(self):
        for text, expected in (("-PT0,000005S", timedelta(microseconds=-5)),
                               ("-1 day +0:00:01", timedelta(days=-1, seconds=1)),
                               ("-4 15:30", timedelta(days=-4, minutes=15, seconds=30)),
                               ("15:30.01", timedelta(minutes=15, seconds=30.01))):
            self.assertEqual(parse_duration(text), expected)


if __name__ == "__main__":
    unittest.main()
