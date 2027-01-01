"""Exercise actual attach and join displays with a deterministic remote PTY."""

import json
import os
import select
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack

import peer

PROGRAM = r"""
import os, time, tty
tty.setraw(0)
def key(k,reply=b""):
    assert os.read(0,1)==k
    if reply:
        os.write(1,reply)
os.write(1,b"READY")
key(b"a",b"a")
key(b"b",b"b")
key(b"c")
time.sleep(0.035)
os.write(1,b"*")
key(b"d",b"d")
key(b"e",b"e")
key(b"f")
key(b"\r",b"\r\nHIDDEN>")
key(b"G",b"*")
key(b"H",b"*")
for b in [b"I",b"J"]:
    key(b,b"\x1b[38;2;0;0;0;48;2;0;0;0m"+b+b"\x1b[0m")
key(b"K",b"*")
key(b"l",b"l")
key(b"o",b"o")
key(b"p")
key(b"\r")
key(b"q",b"\r\nDONE")
key(b"\x04")
"""
BINARY = "target/release/retern"
BASE = [sys.executable, "scripts/connect.py", "--v7"]
REMOTE = [*sys.argv[1:], "python3", "-u", "-c", PROGRAM]


def stop(p):
    if p.poll() is None:
        p.terminate()
        p.wait(timeout=4)


def run(mode):
    pred = mode != "default"
    fast = mode.startswith("fast-")
    flag = "--predict-fast" if fast else "--predict"
    with ExitStack() as stack:
        name = f"preview-{os.getpid()}"
        if mode.endswith("join"):
            relay = sp.Popen(
                [*BASE, "--relay", name, *REMOTE],
                stdin=sp.DEVNULL,
                stdout=sp.PIPE,
                stderr=sp.DEVNULL,
            )
            stack.callback(stop, relay)
            if relay.stdout.readline() != b"LISTENING\n":
                raise RuntimeError("relay failed to start")
            cmd = [BINARY, "join", name, flag]
        else:
            cmd = [*BASE, *([flag] if pred else []), *REMOTE]
        stats = stack.enter_context(tempfile.TemporaryFile())
        front = peer.frontend(cmd, stats)
        stack.callback(stop, front)
        data = bytearray()

        def expect(token, seconds=4):
            start = len(data)
            end = time.monotonic() + seconds
            while token not in data[start:]:
                left = end - time.monotonic()
                if left <= 0 or not select.select([front.stdout], [], [], left)[0]:
                    raise TimeoutError(f"no {token!r} in {mode}")
                part = os.read(front.stdout.fileno(), 65536)
                if not part:
                    raise RuntimeError(f"{mode} closed early")
                data.extend(part)

        elapsed_ms = []

        def send(ch, reply=None):
            start = time.monotonic()
            front.stdin.write(ch)
            if reply:
                expect(reply)
                elapsed_ms.append(round((time.monotonic() - start) * 1000, 2))

        def preview(ch):
            send(ch, b"\x1b[4m" + ch + b"\x1b[0m" if pred else None)

        expect(b"READY", 12)
        time.sleep(0.25)
        send(b"a", b"a")
        send(b"b", b"\x08b" if fast else b"b")
        # Read until the correction, tolerating a combined PTY read.
        send(b"c", b"*")
        assert (b"\x1b[4mc\x1b[0m" in data) == pred, (mode, elapsed_ms)
        send(b"d", b"d")
        send(b"e", b"e")
        before = time.monotonic()
        preview(b"f")
        if pred:
            expect(b"\x1b[1D\x1b[K")
        else:
            time.sleep(0.2)
        elapsed = round(1000 * (time.monotonic() - before), 2)
        if pred:
            assert 140 <= elapsed < 500
        send(b"\r", b"HIDDEN>")
        send(b"G", b"*")
        send(b"H", b"*")
        send(b"I", b"I")
        send(b"J", b"J")
        send(b"K", b"*")
        send(b"l", b"l")
        send(b"o", b"o")
        preview(b"p")
        send(b"\r", b"\x1b[1D\x1b[K" if pred else None)
        send(b"q", b"DONE")
        send(b"\x04", b"\x1b[?1049l")
        assert front.wait(timeout=10) == 0
        if mode.endswith("join"):
            assert relay.wait(timeout=10) == 0
        stats.seek(0)
        report = stats.read()
        marker = b"PREDICT predicted=3 confirmed=0 corrected=1 expired=1 cancelled=1"
        if fast:
            marker = (
                b"PREDICT predicted=4 confirmed=1 corrected=1 expired=1 cancelled=1"
            )
        if pred:
            assert marker in report
        else:
            assert b"PREDICT " not in report
        assert data.count(b"\x1b[4m") == (4 if fast else 3 if pred else 0)
        content = data.rpartition(b"\x1b[?1049l")[0]
        observed = sp.check_output([BINARY, "observe"], input=content, timeout=4)
        frame = [line for line in observed.splitlines() if line.startswith(b"FRAME ")][
            -1
        ]
        text = bytes.fromhex(frame.split(b" ", 2)[2].decode()).decode()
        assert text.splitlines()[:3] == ["READYab*de", "HIDDEN>**IJ*lo", "DONE"]
        print(
            json.dumps(
                {
                    "mode": mode,
                    "silence_rollback_ms": elapsed if pred else None,
                    "first_two_ms": elapsed_ms[:2],
                    "verified": True,
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    for case in ("default", "attach", "join", "fast-attach", "fast-join"):
        run(case)
