import io
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest

SAMPLE = """import unittest
class Fast(unittest.TestCase):
    def test_api(self): print('api')
    def test_api_slow(self): print('slow')
    def test_Extra(self): print('extra')
class Other(unittest.TestCase):
    def test_api(self): print('other')
"""


class Exclusions(unittest.TestCase):
    def test_loader(self):
        class Sample(unittest.TestCase):
            def test_run(self): pass
            def test_skip(self): pass
            def test_Skip(self): pass

        loader = unittest.TestLoader()
        self.assertIsNone(loader.testNameExcludePatterns)
        loader.testNameExcludePatterns = ["*Sample.test_skip", "test_run"]
        self.assertEqual(loader.getTestCaseNames(Sample), ["test_Skip", "test_run"])
        loader.testNamePatterns = ["*test_skip", "*test_run"]
        self.assertEqual(loader.getTestCaseNames(Sample), ["test_run"])
        loader.testNameExcludePatterns = []
        self.assertEqual(loader.getTestCaseNames(Sample), ["test_run", "test_skip"])
        loader.testNamePatterns = []
        self.assertEqual(loader.getTestCaseNames(Sample), [])

    def test_commands(self):
        with tempfile.TemporaryDirectory() as d:
            Path(d, "test_sample.py").write_text(SAMPLE)
            for args, names in [
                (["--exclude", "slow", "--exclude", "*Other.*", "test_sample"], ["api", "extra"]),
                (["discover", "-k", "api", "--exclude", "*Fast.test_api*"], ["other"]),
                (["--exclude", "*.Fast.*", "--exclude", "Other"], []),
                (["--exclude", "extra", "-k", "Extra", "test_sample.Fast"], ["extra"]),
                (["--exclude", "api", "test_sample.Fast.test_api"], ["api"]),
                (["-k", "api", "test_sample"], ["api", "other", "slow"]),
            ]:
                with self.subTest(args=args):
                    result = subprocess.run([sys.executable, "-B", "-m", "unittest", *args],
                                            cwd=d, capture_output=True, text=True, timeout=15)
                    self.assertEqual(result.returncode, 0 if names else 5, result.stderr)
                    self.assertCountEqual(result.stdout.splitlines(), names)
            for cmd in ([], ["discover"]):
                text = subprocess.check_output([sys.executable, "-B", "-m", "unittest",
                                                *cmd, "-h"], cwd=d, text=True)
                self.assertIn("--exclude", text)

    def test_reused_loader(self):
        module = types.ModuleType("test_sample")
        exec(SAMPLE.replace("print", "str"), module.__dict__)
        loader = unittest.TestLoader()
        old = ["*Other.*"]
        loader.testNameExcludePatterns = old
        for args, count in [(["--exclude", "slow"], 2), ([], 3)]:
            p = unittest.main(module, argv=["runner", *args], exit=False,
                              testLoader=loader, testRunner=unittest.TextTestRunner(stream=io.StringIO()))
            self.assertEqual(p.result.testsRun, count)
            self.assertEqual(loader.testNameExcludePatterns, ["*Other.*"])
            self.assertEqual(old, ["*Other.*"])

    def test_error_restores_loader(self):
        class Broken(unittest.TestLoader):
            def loadTestsFromModule(self, *args, **kwargs):
                raise RuntimeError("load failed")
        loader = Broken()
        loader.testNameExcludePatterns = ["*old*"]
        with self.assertRaisesRegex(RuntimeError, "load failed"):
            unittest.main(types.ModuleType("dummy"), argv=["runner", "--exclude", "tmp"],
                          exit=False, testLoader=loader)
        self.assertEqual(loader.testNameExcludePatterns, ["*old*"])


if __name__ == "__main__":
    unittest.main()
