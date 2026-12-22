import inspect
import io
import unittest
import warnings
import zipfile


class Parents(unittest.TestCase):
    def test_opt_in_and_default(self):
        param = inspect.signature(zipfile.ZipFile.mkdir).parameters["parents"]
        self.assertEqual(param.kind, inspect.Parameter.KEYWORD_ONLY)
        self.assertIs(param.default, False)
        with zipfile.ZipFile(io.BytesIO(), "w") as archive:
            archive.mkdir("a/b")
            with self.assertWarns(UserWarning):
                archive.mkdir("a/b/")
            self.assertEqual(archive.namelist(), ["a/b/", "a/b/"])

    def test_order_and_modes(self):
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as archive:
            archive.mkdir("docs", 0o700)
            archive.writestr("docs/é/file", b"body")
        with zipfile.ZipFile(data, "a") as archive, warnings.catch_warnings():
            warnings.simplefilter("error")
            archive.mkdir("docs/é/old/v1", 0o751, parents=True)
            archive.mkdir("docs/é/old/v1/", 0o750, parents=True)
            archive.mkdir("docs", 0o755, parents=True)
            archive.mkdir("new", parents=True)
        with zipfile.ZipFile(data) as archive:
            self.assertIsNone(archive.testzip())
            self.assertEqual(archive.read("docs/é/file"), b"body")
            self.assertEqual(archive.namelist(), ["docs/", "docs/é/file", "docs/é/",
                                                  "docs/é/old/", "docs/é/old/v1/", "new/"])
            for name, mode in [("docs/", 0o700), ("docs/é/", 0o751),
                               ("docs/é/old/", 0o751), ("docs/é/old/v1/", 0o751)]:
                self.assertEqual(archive.getinfo(name).external_attr,
                                 ((0o40000 | mode) << 16) | 0x10)

    def test_info(self):
        data = io.BytesIO()
        info = zipfile.ZipInfo("α/β/", (2020, 5, 6, 12, 0, 0))
        info.CRC = info.file_size = info.compress_size = 0
        info.external_attr = (0o40711 << 16) | 0x10
        info.comment = b"leaf"
        with zipfile.ZipFile(data, "w") as archive:
            archive.mkdir(info, 0o755, parents=True)
            with self.assertRaises(ValueError):
                archive.mkdir(zipfile.ZipInfo("not/a/dir"), parents=True)
        with zipfile.ZipFile(data) as archive:
            self.assertEqual(archive.namelist(), ["α/", "α/β/"])
            self.assertEqual(archive.getinfo("α/").external_attr >> 16, 0o40755)
            leaf = archive.getinfo("α/β/")
            self.assertEqual(leaf.external_attr >> 16, 0o40711)
            self.assertEqual(leaf.date_time, (2020, 5, 6, 12, 0, 0))
            self.assertEqual(leaf.comment, b"leaf")

    def test_conflicts(self):
        for name in ("a", "a/b", "a/b/c"):
            with self.subTest(name=name), zipfile.ZipFile(io.BytesIO(), "w") as archive:
                archive.writestr(name, b"contents")
                with self.assertRaises(FileExistsError):
                    archive.mkdir("a/b/c/", parents=True)
                self.assertEqual(archive.namelist(), [name])
                self.assertEqual(archive.read(name), b"contents")


if __name__ == "__main__":
    unittest.main()
