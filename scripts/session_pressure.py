"""Check expiration and cleanup with a PTY that never consumes a large paste."""

import os
import subprocess as sp
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, frame, identity, line, stop

with tempfile.TemporaryDirectory() as temp, ExitStack() as stack:
    root = Path(temp)
    client = root / "client"
    pin = identity(client)
    name = "full-" + str(os.getpid())

    def launch(*a, home=client):
        p = sp.Popen(
            [EXE, *a],
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            bufsize=0,
            env={**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)},
        )
        stack.callback(stop, p)
        return p

    program = """import os,time,signal,tty
tty.setraw(0)
if os.fork()==0:
 signal.signal(signal.SIGHUP,signal.SIG_IGN)
 def done(*a):
    open('stopped','w').close()
    os._exit(0)
 signal.signal(signal.SIGTERM,done)
 print('READY',flush=True)
 time.sleep(0.25)
 for i in range(64):
    print(chr(13)+'PROGRESS-%02d'%i,end='',flush=True)
    time.sleep(0.035)
time.sleep(25)
"""
    old = Path.cwd()
    home = root / "host"
    home.mkdir(mode=0o700)
    host = sp.Popen(
        [
            str(old / EXE),
            "serve-session",
            "127.0.0.1:0",
            pin,
            "--ttl",
            "1",
            "--",
            sys.executable,
            "-u",
            "-c",
            program,
        ],
        cwd=home,
        stdout=sp.PIPE,
        bufsize=0,
        env={**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)},
    )
    stack.callback(stop, host)
    _, addr, pin = line(host).decode().split()
    p = launch("open", name, addr, pin)
    assert line(p) == b"LISTENING\n"
    f = launch("watch", name)
    frame(f, b"READY")
    f.stdin.write(b"x" * 96000)
    frame(f, b"PROGRESS-63", timeout=5)
    p.kill()
    p.wait(timeout=2)
    assert host.wait(timeout=13) == 0
    assert (home / "stopped").exists()
    print(
        "blocked PTY kept delivering output, expired and its process group received TERM"
    )
