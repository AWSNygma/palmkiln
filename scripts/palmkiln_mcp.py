#!/usr/bin/env python3
"""MCP server for Palmkiln games: an agent launches a game headless and drives it through
live control (PK_CONTROL=stdin), frame by frame, seeing captures as images.

Register it with an MCP client as a stdio server:

    {"command": "python3", "args": ["/path/to/palmkiln/scripts/palmkiln_mcp.py"]}

Tools: launch, step, send, capture, dump, targets, quit. Python 3.9+, standard library only.
One game runs at a time; launching again stops the previous one.
"""

import base64
import json
import os
import queue
import shlex
import subprocess
import sys
import tempfile
import threading
import time

PROTOCOL = "2025-06-18"
REPLY_TIMEOUT = 120.0


class Game:
    """A game process under live control; its stdout read on a thread into a queue."""

    def __init__(self, argv, cwd, env, prefix):
        self.prefix = prefix
        self.lines = queue.Queue()
        # Replies to commands that timed out: they may still come, before later ones.
        self.late = 0
        self.proc = subprocess.Popen(argv, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.proc.stdout:
            self.lines.put(line.rstrip("\n"))
        self.lines.put(None)

    def wait_for(self, predicate, timeout=REPLY_TIMEOUT):
        """Lines until one matches; returns (match, other lines)."""
        other = []
        end = time.time() + timeout
        while True:
            try:
                line = self.lines.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                raise RuntimeError("timed out waiting for the game; output so far:\n" + "\n".join(other[-40:]))
            if line is None:
                raise RuntimeError("the game exited; output:\n" + "\n".join(other[-40:]))
            if predicate(line):
                return line, other
            other.append(line)

    def command(self, line, timeout=None):
        """Send one live-control command; return its [control] reply and other output.

        The game answers each line once and blank lines and comments not at all, so exactly
        one real line goes out per call; otherwise replies and commands would fall out of step."""
        line = line.strip()
        if not line or line.startswith("#") or "\n" in line or "\r" in line:
            raise ValueError("one command, not empty or a comment")
        if self.proc.poll() is not None:
            raise RuntimeError("the game is not running")
        end = time.time() + (timeout or REPLY_TIMEOUT)
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()
        self.late += 1
        other = []
        while True:
            reply, more = self.wait_for(lambda l: l.startswith("[control] "), end - time.time())
            other += more
            self.late -= 1
            if self.late == 0:
                return reply[len("[control] "):], other

    def stop(self):
        if self.proc.poll() is None:
            try:
                self.proc.stdin.write("quit\n")
                self.proc.stdin.flush()
                self.proc.wait(timeout=5)
            except Exception:
                self.proc.kill()


GAME = None

TOOLS = [
    {
        "name": "launch",
        "description": "Start a Palmkiln game paused before frame 1, with no window (headless), no audio and the fixed 1/60 s clock. `command` is the game: a binary path or a command line such as `cargo run --release -p hello`. Returns the startup output.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Binary or command line"},
                "cwd": {"type": "string", "description": "Working directory (default: the Palmkiln repo)"},
                "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Extra environment, such as PK_DEVICE or PK_LANG"},
                "prefix": {"type": "string", "description": "The game's flag prefix (PK unless it configures another, such as SF for Deadwall)"},
                "window": {"type": "boolean", "description": "Open a window instead of running headless"},
            },
            "required": ["command"],
        },
    },
    {"name": "step", "description": "Run n frames (default 1) and return the frame number reached.", "inputSchema": {"type": "object", "properties": {"frames": {"type": "integer", "minimum": 1}}}},
    {
        "name": "send",
        "description": "Send a live-control or input-script command (or several, one a line): `tap menu.play`, `drag 900,500 300,500 20`, `pinch 850,400 1.5 15`, `key Space`, `type \"Mark\"`, `button A`, `memory`, `pause`. Input starts on the next frame; `step` to see it.",
        "inputSchema": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]},
    },
    {"name": "capture", "description": "The current frame as a PNG image.", "inputSchema": {"type": "object", "properties": {}}},
    {"name": "dump", "description": "The current frame as JSON: size, safe area, counts, every named target with its rect, role and value, the text drawn, and the game's own state.", "inputSchema": {"type": "object", "properties": {}}},
    {"name": "targets", "description": "Names of the targets on screen (tappable by name).", "inputSchema": {"type": "object", "properties": {}}},
    {"name": "quit", "description": "Stop the game.", "inputSchema": {"type": "object", "properties": {}}},
]


def text(s, error=False):
    return {"content": [{"type": "text", "text": s}], "isError": error}


def call(name, args):
    global GAME
    if name == "launch":
        if GAME:
            GAME.stop()
        cmd = args["command"]
        argv = shlex.split(cmd)
        prefix = args.get("prefix") or "PK"
        env = dict(os.environ)
        env.update({f"{prefix}_CONTROL": "stdin", f"{prefix}_MUTE": "1"})
        if not args.get("window"):
            env[f"{prefix}_HEADLESS"] = "1"
        env.update(args.get("env") or {})
        cwd = args.get("cwd") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        GAME = Game(argv, cwd, env, prefix)
        _, out = GAME.wait_for(lambda l: l.startswith("[control] ready"), timeout=900)
        return text("ready, paused before frame 1\n" + "\n".join(out[-20:]))
    if GAME is None:
        return text("no game running: call launch first", True)
    if name == "step":
        n = max(1, int(args.get("frames") or 1))
        reply, out = GAME.command(f"step {n}", REPLY_TIMEOUT + n * 0.1)
        return text("\n".join(out + [reply]))
    if name == "send":
        lines = [l for l in (l.strip() for l in args["command"].splitlines()) if l and not l.startswith("#")]
        if not lines:
            return text("nothing to send", True)
        shown = []
        for line in lines:
            reply, out = GAME.command(line)
            shown += out + [reply]
            if reply.startswith("error"):
                return text("\n".join(shown), True)
        return text("\n".join(shown))
    if name == "capture":
        path = os.path.join(tempfile.gettempdir(), f"palmkiln-mcp-{os.getpid()}.png")
        reply, out = GAME.command(f'capture "{path}"')
        if not reply.startswith("ok"):
            return text(reply, True)
        with open(path, "rb") as f:
            data = base64.b64encode(f.read()).decode()
        return {"content": [{"type": "image", "data": data, "mimeType": "image/png"}, {"type": "text", "text": reply}], "isError": False}
    if name == "dump":
        reply, _ = GAME.command("dump")
        return text(reply)
    if name == "targets":
        reply, _ = GAME.command("targets")
        return text(reply)
    if name == "quit":
        GAME.stop()
        GAME = None
        return text("stopped")
    return text(f"unknown tool {name}", True)


def handle(msg):
    method = msg.get("method")
    if method == "initialize":
        return {"protocolVersion": msg.get("params", {}).get("protocolVersion", PROTOCOL), "capabilities": {"tools": {}}, "serverInfo": {"name": "palmkiln", "version": "0.1"}}
    if method == "tools/list":
        return {"tools": TOOLS}
    if method == "tools/call":
        p = msg.get("params", {})
        try:
            return call(p.get("name"), p.get("arguments") or {})
        except Exception as e:
            return text(str(e), True)
    if method == "ping":
        return {}
    raise KeyError(method)


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if not isinstance(msg, dict) or "id" not in msg:
            continue  # a notification (initialized, cancelled)
        try:
            out = {"jsonrpc": "2.0", "id": msg["id"], "result": handle(msg)}
        except KeyError as e:
            out = {"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": f"no method {e}"}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    if GAME:
        GAME.stop()


if __name__ == "__main__":
    main()
