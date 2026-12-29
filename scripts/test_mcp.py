#!/usr/bin/env python3
"""Tests for palmkiln_mcp.py against a stand-in game: python3 scripts/test_mcp.py"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import palmkiln_mcp as mcp  # noqa: E402

# Answers as live control does: once a line, never for blank lines and comments.
FAKE = """
import sys, time
print("[control] ready (paused before frame 1)", flush=True)
for line in sys.stdin:
    line = line.strip()
    if not line or line.startswith("#"): continue
    if line == "quit": break
    if line.startswith("slow"): time.sleep(0.6)
    print("noise", flush=True)
    print("[control] " + ("error bad" if line == "bad" else "ok " + line), flush=True)
"""


class Mcp(unittest.TestCase):
    def setUp(self):
        self.game = mcp.GAME = mcp.Game([sys.executable, "-c", FAKE], None, dict(os.environ), "PK")
        self.game.wait_for(lambda l: l.startswith("[control] ready"))

    def tearDown(self):
        self.game.stop()
        self.game.proc.stdin.close()
        self.game.proc.stdout.close()

    def say(self, name, **args):
        r = mcp.call(name, args)
        return r["content"][-1]["text"].splitlines(), r["isError"]

    def test_several_lines_stay_in_step(self):
        out, err = self.say("send", command="tap a\n\n# note\ntap b\n")
        self.assertEqual((out, err), (["noise", "ok tap a", "noise", "ok tap b"], False))
        self.assertEqual(self.say("step", frames=5)[0][-1], "ok step 5")

    def test_nothing_to_send_answers_at_once(self):
        self.assertEqual(self.say("send", command="  \n# only a note"), (["nothing to send"], True))

    def test_an_error_stops_the_rest(self):
        out, err = self.say("send", command="tap a\nbad\ntap b")
        self.assertTrue(err)
        self.assertEqual(out[-1], "error bad")
        self.assertEqual(self.say("dump")[0][-1], "ok dump")

    def test_a_late_reply_is_not_taken_for_the_next(self):
        with self.assertRaises(RuntimeError):
            self.game.command("slow", 0.1)
        self.assertEqual(self.game.command("dump")[0], "ok dump")


if __name__ == "__main__":
    unittest.main()
