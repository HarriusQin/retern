"""Exercise actual local detach, idle expiry and authenticated resume."""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from session_test import EXE, PROGRAM, frame, identity, line, stop


def main():
    with ExitStack() as scope:
        folder = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        name = "idle-" + str(os.getpid())
        pin = identity(folder / "client")

        def spawn(*args, role="client"):
            p = subprocess.Popen(
                [EXE, *args],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                bufsize=0,
                env=dict(
                    os.environ,
                    RETERN_HOME=str(folder / role),
                    TERN_HOME=str(folder / role),
                    TERN_SESSION_V4="1",
                    TERN_ADAPT_IDLE="1",
                    TERN_SESSION_STATS="1",
                ),
            )
            scope.callback(stop, p)
            return p

        host = spawn(
            "serve-session",
            "127.0.0.1:0",
            pin,
            "--ttl",
            "20",
            "--",
            sys.executable,
            "-u",
            "-c",
            PROGRAM,
            role="server",
        )
        _, address, peer = line(host).decode().split()
        relay = spawn("open", name, address, peer)
        assert line(relay) == b"LISTENING\n"
        text = b"READY-"
        for i in range(4):
            watch = spawn("watch", name)
            screen = frame(watch, text)
            if not i:
                text = re.search(rb"READY-\d+:", screen)[0]
            watch.stdin.write(b"a")
            text += b"a"
            frame(watch, text)
            stop(watch)
            time.sleep(0.2)
        start = time.monotonic()
        assert relay.wait(timeout=36) == 0
        waited = round(time.monotonic() - start, 2)
        assert 29 <= waited < 36
        relay = spawn("resume", name)
        assert line(relay) == b"LISTENING\n"
        watch = spawn("watch", name)
        frame(watch, text)
        watch.stdin.write(b"b")
        frame(watch, text + b"b")
        watch.stdin.write(b"q")
        assert (
            watch.wait(timeout=10)
            == relay.wait(timeout=10)
            == host.wait(timeout=10)
            == 0
        )
        trace = host.stdout.read().split()
        assert b"final=ok" in trace and b"temporal_v4=1" in trace
        print(
            json.dumps(
                {"returns": 3, "idle_s": waited, "same_pty": True, "final": "ok"}
            )
        )


if __name__ == "__main__":
    main()
