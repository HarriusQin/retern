"""Run two interactive clients on different real terminal sizes, with a third observer."""

import errno
import fcntl
import os
import pty
import re
import select
import signal
import struct
import subprocess as sp
import sys
import tempfile
import termios
import time
from contextlib import ExitStack

from session_test import EXE, frame, stop

APP = r"""
import os, tty
tty.setraw(0)
os.write(1,b"READY")
while ch := os.read(0,1):
    if ch==b"q": break
    w,h=os.get_terminal_size(0)
    line=ch+b"-%dx%d"%(w,h)
    os.write(1,b"\x1b[2J\x1b[%d;%dH"%(h,w-16)+"归燕".encode()+line)
"""


class Window:
    def __init__(self, env, cols, rows, *args):
        self.pid, self.fd = pty.fork()
        if not self.pid:
            os.execve(EXE, [EXE, *args], env)
        self.resize(cols, rows)
        self.output = b""

    def resize(self, cols, rows):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def until(self, marker):
        end = time.monotonic() + 5
        while time.monotonic() < end:
            if not select.select([self.fd], [], [], 0.05)[0]:
                continue
            try:
                data = os.read(self.fd, 8192)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b""
            if not data:
                assert marker is None, (marker, self.output[-180:])
                return
            self.output += data
            if marker and marker in self.output:
                return
        raise TimeoutError((marker, self.output[-180:]))

    def close(self):
        if self.pid:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
            os.close(self.fd)
            self.pid = None

    def detach(self):
        os.write(self.fd, b"\x1d")
        self.until(None)
        pid, status = os.waitpid(self.pid, 0)
        os.close(self.fd)
        self.pid = None
        assert pid and status == 0
        assert b"\x1b[?1049l" in self.output and b"\x1b[23;0t" in self.output


def main():
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        env = dict(os.environ, RETERN_HOME=tmp, TERM="xterm-256color")
        name = "windows-" + str(os.getpid())

        def open_window(cols, rows, *args):
            window = Window(env, cols, rows, *args)
            stack.callback(window.close)
            return window

        a = open_window(96, 24, "new", name, "--", sys.executable, "-u", "-c", APP)
        stack.callback(
            sp.run, [EXE, "stop", name], env=env, capture_output=True, timeout=6
        )
        a.until(b"READY\x1b")
        view = sp.Popen(
            [EXE, "attach", name, "--readonly", "--watch"],
            env=env,
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            bufsize=0,
        )
        stack.callback(stop, view)
        frame(view, b"READY")
        b = open_window(40, 10, "attach", name, "--readonly")
        b.until(b"readonly")
        time.sleep(0.35)
        os.write(b.fd, b"X")
        os.write(a.fd, b"A")
        frame(view, b"A-96x24")
        b.until(b"A-96x24")
        assert "归燕".encode() in b.output
        for row, col in re.findall(rb"\x1b\[(\d+);(\d+)H", b.output):
            assert 1 <= int(row) <= 10 and 1 <= int(col) <= 40, (row, col)
        b.detach()
        c = open_window(80, 20, "takeover", name)
        c.until(b"writer")
        a.until(b"readonly")
        time.sleep(0.35)
        os.write(a.fd, b"X")
        os.write(c.fd, b"B")
        frame(view, b"B-80x20")
        a.resize(110, 40)
        c.resize(74, 16)
        time.sleep(0.4)
        os.write(c.fd, b"C")
        frame(view, b"C-74x16")
        c.detach()
        a.detach()
        assert b"X-" not in a.output
        owner = sp.Popen(
            [EXE, "attach", name, "--watch"],
            env=env,
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            bufsize=0,
        )
        stack.callback(stop, owner)
        frame(owner, b"C-74x16")
        owner.stdin.write(b"q")
        assert owner.wait(timeout=6) == view.wait(timeout=6) == 0
        print(
            "PTY sizes 96x24, 40x10, 80x20, 74x16, CJK viewport, handoff and Ctrl+] passed"
        )


if __name__ == "__main__":
    main()
