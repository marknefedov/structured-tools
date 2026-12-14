"""Controls for the apd surface comparison, independent of Go and tiktoken."""

import unittest
from unittest.mock import Mock, patch

import surfaces


class SurfaceTests(unittest.TestCase):
    @patch("surfaces.rpc")
    def test_catalog_is_discovered(self, rpc):
        ready = {"tools": [{"name": "references"}]}
        initial = [{"instructions": "guide"}, None]
        rpc.side_effect = [*initial, ready]
        setup = surfaces.initialize(None, len)
        self.assertEqual(setup["instructions_tokens"], 5)
        self.assertNotIn("load_query_tokens", setup)
        self.assertEqual(rpc.call_count, 3)

        rpc.side_effect = [
            *initial,
            {"tools": [{"name": "load_tool"}]},
            {"content": [{"text": "ok"}]},
            ready,
        ]
        loaded = surfaces.initialize(None, len)
        self.assertEqual(loaded["load_response_tokens"], 2)
        self.assertEqual(
            loaded["refreshed_catalog_tokens"], setup["initial_catalog_tokens"]
        )
        self.assertEqual(
            rpc.call_args_list[-2].args[2],
            {"name": "load_tool", "arguments": {"tool": "references"}},
        )

    def test_repeated_lines_and_prime(self):
        cases = {("bigint.go", "BigInt/Cmp"): {"a.go": [1, 1, 3]}}
        reply = '{"call_like":{"a.go":[1,1,3]},"other":{}}'
        query = Mock(return_value=("ask", reply))
        with patch(
            "surfaces.time.perf_counter", side_effect=[0, 100, 100, 101, 101, 104]
        ):
            info = surfaces.batch_series(query, cases, len, 2, True)
        self.assertEqual(info["prime_ms"], 100000)
        self.assertEqual(info["median_ms"], 2000)
        self.assertEqual(info["iqr_ms"], 1000)
        self.assertEqual(info["query_tokens"], 3)
        for wrong in ("1,3,3", "1,3", "true,1,3"):
            query.return_value = ("ask", reply.replace("1,1,3", wrong))
            with self.assertRaises(ValueError):
                surfaces.batch_series(query, cases, len, 2, True)
