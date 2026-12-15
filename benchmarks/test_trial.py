"""Local controls for the command adapter. No server or vocabulary required."""

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import trial


class TrialTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("bash"), "requires Bash")
    def test_rounds(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp, "checkout")
            repo.mkdir()
            log = Path(tmp, "trial.jsonl")
            cmd = "read value || echo eof\necho error >&2\nexit 3\n"
            out = trial.record(repo, log, None, cmd)
            self.assertEqual(out, "Round 1/18. Exit 3.\neof\nerror\n")
            self.assertEqual(json.loads(log.read_text())["command"], cmd)
            cmd = "st -c 'echo \"$STRUCTURED_TOOLS_KEEP_WARM_SECS $STRUCTURED_TOOLS_TIMEOUT_SECS\"'"
            out = trial.record(repo, log, Path(shutil.which("bash")), cmd)
            self.assertEqual(out, "Round 2/18. Exit 0.\n240 65\n")
            with patch.dict("os.environ", STRUCTURED_TOOLS_KEEP_WARM_SECS="90"):
                out = trial.record(
                    repo, log, Path(shutil.which("bash")), cmd, default_lease=True
                )
            self.assertEqual(out, "Round 3/18. Exit 0.\n 65\n")
            with self.assertRaisesRegex(ValueError, "outside"):
                trial.record(repo, repo / "log", None, "false")
            log.write_text(log.read_text() * 9)
            with self.assertRaisesRegex(ValueError, "limit"):
                trial.record(repo, log, None, "false")

    @patch("trial.subprocess.run")
    def test_trim_and_timeout(self, run):
        run.return_value = Mock(stdout=("é" * 19001).encode(), returncode=0)
        out = trial.measure(".", {}, "x", 1)["output"]
        self.assertEqual(
            out,
            "Round 1/18. Exit 0.\n"
            + "é" * 14000
            + "\n...trimmed...\n"
            + "é" * 4800
            + "\n",
        )
        run.side_effect = subprocess.TimeoutExpired("x", 155, output=b"partial")
        out = trial.measure(".", {}, "x", 2)["output"]
        self.assertEqual(out, "Round 2/18. Exit 124.\npartial\nShell timeout.\n")

    def test_summary_reads_only(self):
        token = Mock()
        token.get_encoding.return_value.encode_ordinary.side_effect = list
        log = Mock()
        log.read_text.return_value = (
            '{"command":"exit","output":"ok","start":1,"seconds":0.5}'
        )
        with (
            patch.dict(sys.modules, {"tiktoken": token, "tiktoken.load": token.load}),
            patch("trial.subprocess.run") as run,
        ):
            report = trial.summary(log)
        run.assert_not_called()
        token.get_encoding.assert_called_once_with("o200k_base")
        self.assertEqual(report["command_tokens"], 4)
        self.assertEqual(report["output_tokens"], 2)
        self.assertEqual(report["total_tokens"], 6)
