"""Offline harness controls. A two-line project stands in for a pinned clone."""

import argparse
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import suite


class SuiteTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / "source"
        self.repo.mkdir()
        self.fixture = self.root / "chi"
        self.fixture.mkdir()
        here = patch.object(suite, "HERE", self.root)
        here.start()
        self.addCleanup(here.stop)
        (self.repo / "main").write_text("first\nsecond\n")
        (self.repo / ".gitignore").write_text("local\n")
        for cmd in [
            ("init", "-q"),
            ("add", "."),
            (
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.org",
                "commit",
                "-qm",
                "fixture",
            ),
        ]:
            suite.git(self.repo, *cmd)
        (self.repo / "local").write_text("ignored")
        self.cases = [
            {"file": "main", "before": "first", "after": str(i), "bug": i % 2 == 1}
            for i in range(1, 11)
        ]
        self.pin = suite.git(self.repo, "rev-parse", "HEAD").decode().strip()
        (self.fixture / "cases.json").write_text(
            json.dumps({"commit": self.pin, "cases": self.cases})
        )

    def test_isolated_blind_copies(self):
        cases = suite.load("chi", self.repo)
        output = self.root / "review"
        suite.prepare("chi", self.repo, output, cases, suite.selection("6:10"))
        self.assertEqual(len(list(output.iterdir())), 5)
        for i in range(6, 11):
            cwd = output / str(i)
            self.assertEqual(suite.git(cwd, "status", "--porcelain"), b" M main\n")
            self.assertEqual(
                suite.git(cwd, "rev-parse", "HEAD").decode().strip(), self.pin
            )
            self.assertFalse((cwd / "local").exists())
            self.assertFalse((cwd / "cases.json").exists())
            self.assertFalse((cwd / "main").samefile(self.repo / "main"))
            self.assertEqual((cwd / "main").read_text(), f"{i}\nsecond\n")
        self.assertEqual((self.repo / "main").read_text(), "first\nsecond\n")
        with self.assertRaises(FileExistsError):
            suite.prepare("chi", self.repo, output, cases, [1])
        with self.assertRaises(ValueError):
            suite.prepare("chi", self.repo, self.repo / "nested", cases, [1])

    def test_reject_stale_source_or_unmatched_edits(self):
        with self.assertRaises(ValueError):
            suite.checkout(
                "chi", self.repo, self.root / "one", dict(self.cases[0], before="\n")
            )
        with self.assertRaises(ValueError):
            suite.checkout(
                "chi",
                self.repo,
                self.root / "two",
                dict(self.cases[0], file="../source/main"),
            )
        (self.repo / "main").write_text("modified")
        with self.assertRaisesRegex(ValueError, "clean"):
            suite.load("chi", self.repo)
        with self.assertRaises(argparse.ArgumentTypeError):
            suite.selection("0:5")

    def test_strict_verdicts(self):
        probe = self.fixture / "verify.sh"
        probe.write_text('! grep -q "^1$" "$1/main"\n')
        suite.verify("chi", self.repo, self.cases, [1, 2])
        for script, failure in [
            ("exit 1", "original"),
            ("exit 0", "proposed"),
            ('grep -q "^first$" "$1/main" || exit 2', "got 2"),
        ]:
            probe.write_text(script + "\n")
            with self.assertRaisesRegex(ValueError, failure):
                suite.verify("chi", self.repo, self.cases, [1])
        with (
            patch.object(suite, "checkout"),
            patch.object(
                subprocess, "run", side_effect=subprocess.TimeoutExpired("probe", 120)
            ),
            self.assertRaises(subprocess.TimeoutExpired),
        ):
            suite.verify("chi", self.repo, self.cases, [1])


if __name__ == "__main__":
    unittest.main()
