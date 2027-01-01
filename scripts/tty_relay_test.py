"""Exercise detach mid-read, warm rejoin, CJK/SGR and resize on a real controlling TTY."""

import os
import pty
import select
import shlex
import signal
import subprocess as sp
import sys
import tempfile
import termios
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, identity, line, stop
from tty_replay import final_screen

name = "tty-" + str(os.getpid())
base = ["python3", "scripts/connect.py", "--relay", name, *sys.argv[1:]]
command = r"""printf '\033[4:3;58:2::12:45:78m终端\033[0m READY'; read x; printf 'received-%s ' "$x"; stty size"""


def run(detach):
    pid, fd = pty.fork()
    if not pid:
        os.execv("target/release/retern", ["retern", "join", name])
    termios.tcsetwinsize(fd, (24, 96))
    sent = False
    data = b""
    end = time.monotonic() + 8
    try:
        while time.monotonic() < end:
            if not select.select([fd], [], [], 0.1)[0]:
                continue
            try:
                chunk = os.read(fd, 16384)
            except OSError:
                break
            if not chunk:
                break
            data += chunk
            if not sent and b"READY" in data:
                if detach:
                    os.write(fd, b"o\x1d")
                else:
                    termios.tcsetwinsize(fd, (30, 110))
                    time.sleep(0.55)
                    os.write(fd, b"k\r")
                sent = True
        else:
            os.kill(pid, signal.SIGTERM)
        _, status = os.waitpid(pid, 0)
        assert status == 0 and b"\x1b[?1049l" in data
        assert "终端".encode() in data and b"4:3;58:2::12:45:78" in data
        if not detach:
            assert "received-ok 30 110" in final_screen(data).splitlines()
    finally:
        os.close(fd)


def exercise(p):
    try:
        assert p.stdout.readline() == b"LISTENING\n"
        run(True)
        run(False)
        assert p.wait(timeout=5) == 0
        print(
            "join, detach, cache, exact input, CJK, colored underline, resize, tty restore OK"
        )
    finally:
        if p.poll() is None:
            p.terminate()


if "--session" in sys.argv:
    host, ip, directory = [x for x in sys.argv[1:] if x != "--session"]
    with tempfile.TemporaryDirectory() as home, ExitStack() as stack:
        client = Path(home) / "client"
        pin = identity(client)
        setup = 'set -eu; unset RETERN_HOME; export TERN_HOME="$(mktemp -d)"; trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; '
        cmd = shlex.join(
            [
                directory + "/" + EXE,
                "serve-session",
                ip + ":0",
                pin,
                "--ttl",
                "25",
                "--",
                "sh",
                "-c",
                command,
            ]
        )
        server = sp.Popen(
            [
                "ssh",
                "-nT",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "--",
                host,
                setup + cmd,
            ],
            stdout=sp.PIPE,
        )
        stack.callback(stop, server)
        ready, addr, peer = line(server).decode().split()
        assert ready == "SERVING"
        agent = sp.Popen(
            [EXE, "open", name, addr, peer],
            env={**os.environ, "RETERN_HOME": str(client), "TERN_HOME": str(client)},
            stdin=sp.DEVNULL,
            stdout=sp.PIPE,
        )
        stack.callback(stop, agent)
        exercise(agent)
        assert server.wait(timeout=8) == 0
else:
    with sp.Popen([*base, "sh", "-c", command], stdin=sp.DEVNULL, stdout=sp.PIPE) as p:
        exercise(p)
