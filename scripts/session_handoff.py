"""Take over a live, standalone ReTern PTY and exercise both rotation journals."""

import json
import os
import shlex
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, PROGRAM, frame, identity, line, stop

# The optional deployment shell exits before the first QUIC handshake.
# Only an isolated job with a bounded lifetime survives on the test host.
SUPERVISOR = r"""
import os,sys,subprocess as sp,tempfile
with tempfile.TemporaryDirectory() as root:
    with sp.Popen(sys.argv[1:],cwd=root,env={"PATH":"/usr/bin:/bin","TERN_HOME":root,"HOME":root},stdin=sp.DEVNULL,stdout=sp.PIPE) as child:
        try:
            print(child.stdout.readline().decode().strip(),flush=True)
            child.wait(timeout=90)
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=3)
"""
LAUNCH = r"""
import sys,subprocess as sp
p=sp.Popen(sys.argv[1:],start_new_session=True,stdin=sp.DEVNULL,stdout=sp.PIPE,stderr=sp.DEVNULL)
print(p.stdout.readline().decode().strip(),flush=True)
"""


def run(remote):
    with tempfile.TemporaryDirectory() as temp, ExitStack() as stack:
        root = Path(temp)
        cli = root / "client"
        own = identity(cli)
        name = "take-" + str(os.getpid())

        def local(*args):
            proc = sp.Popen(
                [EXE, *args],
                env={
                    "PATH": "/nonexistent",
                    "RETERN_HOME": str(cli),
                    "TERN_HOME": str(cli),
                },
                stdin=sp.PIPE,
                stdout=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, proc)
            return proc

        if remote:
            host, ip, directory = remote
            python = "/usr/bin/python3"
            command = [
                python,
                "-c",
                LAUNCH,
                python,
                "-c",
                SUPERVISOR,
                directory + "/target/release/reternd",
                "serve-session",
                ip + ":0",
                own,
                "--ttl",
                "25",
                "--",
                python,
                "-u",
                "-c",
                PROGRAM,
            ]
            ready = sp.check_output(
                [
                    "ssh",
                    "-nT",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    "BatchMode=yes",
                    "--",
                    host,
                    shlex.join(command),
                ],
                timeout=15,
            )
        else:
            server = sp.Popen(
                [
                    "target/release/reternd",
                    "serve-session",
                    "127.0.0.1:0",
                    own,
                    "--ttl",
                    "25",
                    "--",
                    sys.executable,
                    "-u",
                    "-c",
                    PROGRAM,
                ],
                env={
                    **os.environ,
                    "RETERN_HOME": str(root / "host"),
                    "TERN_HOME": str(root / "host"),
                },
                stdout=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, server)
            ready = line(server)
        header, addr, pin = ready.decode().split()
        assert header == "SERVING"
        started = time.monotonic()
        old = local("open", name, addr, pin)
        assert line(old) == b"LISTENING\n"
        watch = local("watch", name)
        screen = frame(watch, b"READY-")
        initial_ms = round((time.monotonic() - started) * 1000, 2)
        prefix = screen.split(b":", 1)[0] + b":"
        watch.stdin.write(b"a")
        frame(watch, prefix + b"a")
        original = (cli / ("session-" + name)).read_bytes()
        assert original.startswith(b"TS01")
        # Simulate a journal persisted before commit. The proposed token was
        # never activated, so only the trailing previous credential is usable.
        saved = cli / ("session-" + name + "-second")
        pending = original[:-40] + (2).to_bytes(8, "big") + os.urandom(32)
        saved.write_bytes(pending + original[-56:])
        saved.chmod(0o600)
        take = local("resume", name + "-second")
        assert line(take) == b"LISTENING\n"
        fresh = local("watch", name + "-second")
        frame(fresh, prefix + b"a")
        assert old.wait(timeout=10) != 0
        watch.wait(timeout=3)
        fresh.stdin.write(b"b")
        frame(fresh, prefix + b"ab")
        second = saved.read_bytes()
        assert int.from_bytes(second[-40:-32], "big") == 2 and len(second) == len(
            original
        )
        # Persist the post-commit, pre-welcome state. Only the new token works.
        saved2 = cli / ("session-" + name + "-third")
        saved2.write_bytes(second + original[-56:])
        saved2.chmod(0o600)
        live = local("resume", name + "-third")
        assert line(live) == b"LISTENING\n"
        w = local("watch", name + "-third")
        frame(w, prefix + b"ab")
        assert take.wait(timeout=10) != 0
        assert len(saved2.read_bytes()) == len(original)
        assert local("resume", name).wait(timeout=10) != 0
        w.stdin.write(b"c")
        frame(w, prefix + b"abc")
        w.stdin.write(b"q")
        assert live.wait(timeout=8) == 0 and not saved2.exists()
        if not remote:
            assert server.wait(timeout=6) == 0
        print(
            json.dumps(
                {
                    "standalone": True,
                    "open_ms": initial_ms,
                    "live_takeovers": 2,
                    "before_commit": True,
                    "after_commit": True,
                    "old_denied": True,
                    "same_process": True,
                }
            )
        )


if __name__ == "__main__":
    run(sys.argv[1:])
