#!/usr/bin/env python3
"""Exercise the release wizard on Linux PTYs: python3 scripts/qualify_wizard.py."""

import fcntl
import json
import os
import re
import select
import struct
import subprocess
import tempfile
import termios
import time
import unittest
from contextlib import ExitStack
from pathlib import Path

BINARY = Path(__file__).resolve().parents[1] / "target/release/lecturejet"
CSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")
CONTAINER = b"Container:"
CODEC = b"Video codec:"
NOISE = b"Enable RNNoise noise suppression?"
REPLACE = b"Replace the original input file?"
ESC = b"\x1b"
ENTER = b"\r"


def channel(stack, piped=False):
    master, slave = os.pipe() if piped else os.openpty()
    stack.callback(os.close, master)
    stack.callback(os.close, slave)
    if not piped:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 120, 0, 0))
    return master, slave


def controlling_terminal():
    # Keep /dev/tty reads inside the test, even for mixed pipe/TTY cases.
    fcntl.ioctl(0 if os.isatty(0) else 2, termios.TIOCSCTTY, 0)


class Wizard(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cwd = Path(tmp.name)

    def render(self, status, *flags, steps=(), pipe=None):
        # Missing media deliberately stops completed wizards at preflight.
        args = [BINARY, "render", "lecture.mp4", "--hardware", "off", *flags]
        with ExitStack() as stack:
            tty, slave = channel(stack)
            out, stdout = channel(stack, pipe == "stdout")
            err, stderr = channel(stack, True) if pipe == "stderr" else (tty, slave)
            stdin = subprocess.PIPE if pipe == "stdin" else slave
            proc = stack.enter_context(
                subprocess.Popen(
                    args,
                    cwd=self.cwd,
                    stdin=stdin,
                    stdout=stdout,
                    stderr=stderr,
                    env=dict(os.environ, TERM="xterm", NO_COLOR="1", LC_ALL="C"),
                    start_new_session=True,
                    # This single-threaded PTY runner must set the child's controlling tty.
                    preexec_fn=controlling_terminal,  # noqa: PLW1509
                )
            )
            stack.callback(proc.kill)

            # Keep the slaves (and any stdin pipe) open. Drain queued bytes
            # after exit rather than relying on EOF or Linux PTY EIO.
            transcript = bytearray()
            pending = list(steps)
            offset = 0
            deadline = time.monotonic() + 4
            while True:
                if time.monotonic() >= deadline:
                    self.fail(
                        f"timeout; remaining steps {pending!r}, stderr {transcript[-500:]!r}"
                    )
                done = proc.poll() is not None
                ready, _, _ = select.select([out, err], [], [], 0 if done else 0.02)
                if done and not ready:
                    break
                for fd in ready:
                    chunk = os.read(fd, 4096)
                    self.assertEqual(fd, err, f"unexpected stdout: {chunk!r}")
                    transcript.extend(chunk)
                    self.assertLess(len(transcript), 32768)
                    if pending and pending[0][0] in transcript[offset:]:
                        _, key = pending.pop(0)
                        offset = len(transcript)
                        os.write(tty, key)
            raw = bytes(transcript)
            self.assertFalse(pending, raw)
            self.assertEqual(proc.returncode, status, raw)
            if not steps:
                for marker in (CONTAINER, CODEC, NOISE, REPLACE, ESC):
                    self.assertNotIn(marker, raw)
            return CSI.sub(b"", raw).replace(b"\r", b"").decode()

    def test_escape(self):
        for prompt, flags in [
            (CONTAINER, ()),
            (NOISE, ("--container", "mp4", "--video-codec", "auto")),
            (REPLACE, ("--in-place", "--video-codec", "auto", "--rnnoise=false")),
        ]:
            with self.subTest(prompt=prompt):
                text = self.render(130, *flags, steps=[(prompt, ESC)])
                self.assertIn("cancelled", text)
                self.assertEqual(list(self.cwd.iterdir()), [])

    def test_decline_replacement(self):
        source = self.cwd / "lecture.mp4"
        source.write_bytes(b"original")
        text = self.render(
            130,
            "--in-place",
            "--video-codec",
            "auto",
            steps=[(NOISE, b"n"), (REPLACE, b"n")],
        )
        self.assertIn("cancelled", text)
        self.assertEqual(list(self.cwd.iterdir()), [source])
        self.assertEqual(source.read_bytes(), b"original")

    def test_history(self):
        text = self.render(1, steps=[(CONTAINER, ENTER), (CODEC, ENTER), (NOISE, b"n")])
        # Count emitted answers, including anything later erased by the UI.
        for answer in (
            "Container: mp4",
            "Video codec: auto",
            "Enable RNNoise noise suppression? no",
        ):
            self.assertEqual(text.count(answer), 1, text)
        self.assertIn("No such file", text)

    def test_no_prompt(self):
        for pipe, flags in [
            (None, ("--non-interactive",)),
            ("stdin", ()),
            ("stdout", ()),
            ("stderr", ()),
        ]:
            with self.subTest(pipe=pipe):
                self.assertIn("No such file", self.render(1, *flags, pipe=pipe))
        self.assertIn("--interactive", self.render(2, "--interactive", pipe="stdin"))

    def test_json_on_terminal(self):
        for flags, status, kind in [
            ((), 1, "workflow"),
            (("--interactive",), 2, "usage"),
        ]:
            with self.subTest(flags=flags):
                error = json.loads(self.render(status, "--json", *flags))
                self.assertEqual(error["schema_version"], 1)
                self.assertEqual(error["error"], kind)
                self.assertEqual(error["exit_code"], status)


if __name__ == "__main__":
    unittest.main(verbosity=2)
