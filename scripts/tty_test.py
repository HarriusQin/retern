"""Smoke-test the real ANSI frontend on a controlling PTY with resize."""

import os
import pty
import select
import signal
import sys
import termios
import time

from tty_replay import final_screen

pid, fd = pty.fork()
if not pid:
    os.execvp(
        "python3",
        [
            "python3",
            "scripts/connect.py",
            *sys.argv[1:],
            "sh",
            "-c",
            """printf '\\033[4:3;58:2::12:45:78m终端\\033[0m READY'; read x; printf 'received-%s ' "$x"; stty size""",
        ],
    )
termios.tcsetwinsize(fd, (24, 96))
data = b""
sent = False
deadline = time.monotonic() + 15
try:
    while time.monotonic() < deadline:
        if not select.select([fd], [], [], 0.2)[0]:
            continue
        try:
            chunk = os.read(fd, 16384)
        except OSError:
            break
        if not chunk:
            break
        data += chunk
        if b"READY" in data and not sent:
            termios.tcsetwinsize(fd, (30, 110))
            time.sleep(0.6)
            os.write(fd, b"ok\r")
            sent = True
    else:
        os.kill(pid, signal.SIGTERM)
    _, status = os.waitpid(pid, 0)
    if status:
        print(repr(data[-500:]))
    assert status == 0 and "终端".encode() in data and b"4:3;58:2::12:45:78" in data
    assert "received-ok 30 110" in final_screen(data).splitlines()
    assert b"\x1b[?1049l" in data
    print(
        "attach: UTF-8, colored underline, input, PTY resize and terminal restoration OK"
    )
finally:
    os.close(fd)
