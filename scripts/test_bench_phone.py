#!/usr/bin/env python3
"""Tests for bench_phone.py that need no device: python3 scripts/test_bench_phone.py"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_phone as b  # noqa: E402

LINE = "[bench] frames=480 skipped=0 fps=60.0 sprites=5000 | frame ms avg=16.667 p50=16.6 p95=17.1 p99=18.0 max=20.0 | game ms avg=0.500 p50=0.5 p95=0.6 p99=0.7 max=1.0 | render-cpu ms avg=0.800 p50=0.8 p95=0.9 p99=1.0 max=2.0 | gpu ms avg=3.000 p50=3.0 p95=3.1 p99=3.2 max=4.0 | constrained=1"


class Bench(unittest.TestCase):
    def test_reads_the_line(self):
        r = b.parse(LINE)
        self.assertEqual((r["fps"], r["gpu"]["avg"], r["render-cpu"]["p95"], r["constrained"]), (60.0, 3.0, 0.9, 1.0))
        self.assertNotIn("gpu", b.parse("[bench] frames=1 fps=2.0 | gpu ms n/a | constrained=0").get("gpu", {}))

    def test_says_what_got_slower(self):
        old = {"2d": b.parse(LINE)}
        new = {"2d": b.parse(LINE.replace("gpu ms avg=3.000", "gpu ms avg=3.600").replace("game ms avg=0.500", "game ms avg=0.600")), "new": b.parse(LINE)}
        # The game's 0.1 ms is 20%, but too small to mean anything.
        self.assertEqual(b.compare(old, new), ([("2d gpu avg", 3.0, 3.6)], []))
        self.assertEqual(b.compare(new, old), ([], [("2d gpu avg", 3.6, 3.0)]))


if __name__ == "__main__":
    unittest.main()
