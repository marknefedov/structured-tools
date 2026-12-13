import unittest

from sync_catalog import rows


class CatalogTests(unittest.TestCase):
    def test_only_direct_lsp_launchers_with_literal_associations(self):
        packages = [
            {"name": "demo-package", "categories": ["LSP"], "bin": {"demo": "", "helper": ""}},
            {"name": "formatter", "categories": ["Formatter"], "bin": {"fmt": ""}},
        ]
        helix = {
            "language-server": {
                "server": {"command": "demo", "args": ["--stdio"]},
                "formatter": {"command": "fmt"},
                "unknown": {"command": "other"},
                "helper": {"command": "helper", "args": ["$HOME/run"]},
            },
            "language": [
                {
                    "name": "example",
                    "language-id": "demo-id",
                    "file-types": ["EX", {"glob": "Build.txt"}, {"glob": "*.baz"}],
                    "roots": ["project.toml", "*.proj"],
                    "language-servers": [{"name": "server"}, "formatter", "unknown", "helper"],
                }
            ],
        }
        (row,) = rows(packages, helix)
        self.assertIn('["demo", "--stdio"]', row)
        self.assertIn('[("ex", "demo-id")], &[("build.txt", "demo-id")]', row)
        self.assertIn('["project.toml"]', row)
        self.assertNotIn("*", row)
        self.assertEqual(rows(packages, helix, {"demo"}), [])
