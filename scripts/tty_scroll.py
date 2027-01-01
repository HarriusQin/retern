"""Count actual local paint bytes and independently replay every paced scroll."""

import itertools
import json
import os
import pty
import random
import select
import signal
import string
import subprocess
import sys
import termios
import time

SHOW = b"\x1b[?25h"
KEYS = (string.ascii_lowercase + "abcdef").encode()
rng = random.Random(4279)
content = [
    "".join(rng.choices(string.ascii_letters + string.digits, k=88)) for _ in range(100)
]


def replay(data):
    lines = subprocess.check_output(
        ["target/release/retern", "observe", "96", "24"], input=data, timeout=5
    ).splitlines()
    frame = [line for line in lines if line.startswith(b"FRAME ")][-1]
    return bytes.fromhex(frame.split(b" ", 2)[2].decode()).decode().split("\n")


def run(adaptive):
    pid, fd = pty.fork()
    if not pid:
        os.environ["TERM"] = "xterm-256color"
        if adaptive:
            os.environ.pop("TERN_NO_SCROLL", None)
        else:
            os.environ["TERN_NO_SCROLL"] = "1"
        os.execvp(
            "python3",
            [
                "python3",
                "scripts/connect.py",
                "--v4",
                *sys.argv[1:],
                "python3",
                "-u",
                sys.argv[3] + "/scripts/echo.py",
                "scroll",
            ],
        )
    termios.tcsetwinsize(fd, (24, 96))
    data = bytearray()
    checkpoints = []

    def read_frame(start, marker=b""):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            if select.select([fd], [], [], 0.25)[0]:
                chunk = os.read(fd, 32768)
                if not chunk:
                    break
                data.extend(chunk)
                pos = data.find(marker, start)
                if pos >= 0 and data.find(SHOW, pos) >= 0:
                    return
        raise TimeoutError("missing completed local paint")

    try:
        read_frame(0, b"READY")
        checkpoints.append(len(data))
        for k in KEYS:
            os.write(fd, bytes([k]))
            read_frame(checkpoints[-1])
            checkpoints.append(len(data))
            time.sleep(0.025)
        os.write(fd, b"\x04")
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if select.select([fd], [], [], 0.25)[0]:
                try:
                    chunk = os.read(fd, 32768)
                except OSError:
                    break
                if not chunk:
                    break
                data.extend(chunk)
        else:
            raise TimeoutError("session did not exit")
        _, status = os.waitpid(pid, 0)
        pid = None
        assert status == 0 and b"\x1b[?1049l" in data
    finally:
        os.close(fd)
        if pid is not None:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
    # No subprocess or screen parsing inside the measurement window.
    for i, end in enumerate(checkpoints[1:], 1):
        grid = replay(data[:end])
        assert (
            grid[0] == KEYS[:i].decode() + "READY"[i:]
            and grid[1:23] == content[i + 2 : i + 24]
            and grid[23] == ""
        ), i
    body = data[checkpoints[0] : checkpoints[-1]]
    scrolls = body.count(b"\x1b[r")
    assert (scrolls > 0) == adaptive
    return {
        "adaptive": adaptive,
        "checked": len(KEYS),
        "tty_bytes": len(body),
        "scrolls": scrolls,
        "per_key": [b - a for a, b in itertools.pairwise(checkpoints)],
    }


if __name__ == "__main__":
    if len(sys.argv) != 4:
        raise SystemExit("usage: tty_scroll.py HOST IP REMOTE_DIR")
    for use_scroll in (False, True):
        print(json.dumps(run(use_scroll)), flush=True)
