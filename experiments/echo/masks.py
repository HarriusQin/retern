"""Check that only authoritative data can be displayed by a fused echo."""

import json
import os
import select
import shlex
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import frame, identity, line, stop

EXE = "target/release/tern-echo-lab"
PROGRAM = r"""
import os,tty
tty.setraw(0)
os.write(1,b"READY_")
while b:=os.read(0,1):
    if b==b"!": break
    if b==b".": continue
    os.write(1,b"*" if b==b"?" else b.upper())
"""
host, ip, directory = sys.argv[1:]
with tempfile.TemporaryDirectory() as home, ExitStack() as stack:
    client = Path(home) / "client"
    pin = identity(client)

    def launch(cmd):
        p = sp.Popen(
            cmd,
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            bufsize=0,
            env={**os.environ, "RETERN_HOME": str(client), "TERN_HOME": str(client)},
        )
        stack.callback(stop, p)
        return p

    setup = 'set -eu; unset RETERN_HOME; export TERN_HOME="$(mktemp -d)"; trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; export TERN_SESSION_STATS=1; '
    server = launch(
        [
            "ssh",
            "-nT",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            host,
            setup
            + shlex.join(
                [
                    directory + "/" + EXE,
                    "serve-session",
                    ip + ":0",
                    pin,
                    "--ttl",
                    "20",
                    "--",
                    "python3",
                    "-u",
                    "-c",
                    PROGRAM,
                ]
            ),
        ]
    )
    _, addr, peer = line(server).decode().split()
    name = f"fused-{os.getpid()}"
    agent = launch([EXE, "open", name, addr, peer])
    assert line(agent) == b"LISTENING\n"
    watch = launch([EXE, "watch", name])
    text = b"READY_"
    frame(watch, text)
    time.sleep(0.18)
    for key, expected in zip(b"ab?c?z", b"AB*C*Z", strict=True):
        watch.stdin.write(bytes([key]))
        text += bytes([expected])
        assert frame(watch, text).strip() == text
    for _ in range(72):
        watch.stdin.write(b".")
        time.sleep(0.02)
    assert not select.select([watch.stdout], [], [], 0.2)[0]
    watch.stdin.write(b"k")
    assert frame(watch, text + b"K").strip() == text + b"K"
    watch.stdin.write(b"!")
    assert agent.wait(timeout=10) == server.wait(timeout=10) == 0
    info = dict(f.split("=") for f in server.stdout.read().decode().split() if "=" in f)
    assert int(info["combined"]) >= 1 and info["final"] == "ok"
    print(
        json.dumps(
            {
                "uppercase": True,
                "masked": True,
                "silent_keys_sent": 72,
                "combined": int(info["combined"]),
                "final": info["final"],
            }
        )
    )
