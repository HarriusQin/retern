"""Lose the return path at the very last redraw, then resume a terminated PTY."""

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from session_test import EXE, PROGRAM, PathSwitch, frame, identity, line, stop


def main(remote):
    with ExitStack() as scope:
        folder = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        name = "eof-" + str(os.getpid())
        pin = identity(folder / "client")

        def spawn(args, role="client"):
            p = subprocess.Popen(
                args,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                bufsize=0,
                env=dict(
                    os.environ,
                    RETERN_HOME=str(folder / role),
                    TERN_HOME=str(folder / role),
                    TERN_SESSION_V4="1",
                    TERN_SESSION_STATS="1",
                ),
            )
            scope.callback(stop, p)
            return p

        program = PROGRAM.replace(
            'if ch==b"q": break', 'if ch==b"q": os.write(1,b"FINAL"); break'
        )
        host, ip, directory = remote or (None, "127.0.0.1", ".")
        command = [
            directory + "/" + EXE,
            "serve-session",
            ip + ":0",
            pin,
            "--ttl",
            "30",
            "--",
            "python3",
            "-u",
            "-c",
            program,
        ]
        if host:
            setup = 'set -eu; export PATH=/opt/homebrew/bin:$PATH; unset RETERN_HOME; export TERN_HOME="$(mktemp -d)" TERN_SESSION_V4=1 TERN_SESSION_STATS=1; trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; '
            command = [
                "ssh",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "--",
                host,
                setup + shlex.join(command),
            ]
        server = spawn(command, role="host")
        _, address, peer = line(server).decode().split()
        path = PathSwitch((ip, int(address.split(":")[-1])))
        scope.callback(path.close)
        relay = spawn(
            [EXE, "open", name, "127.0.0.1:" + str(path.down.getsockname()[1]), peer]
        )
        assert line(relay) == b"LISTENING\n"
        watcher = spawn([EXE, "watch", name])
        label = re.search(rb"READY-\d+:", frame(watcher, b"READY-"))[0]
        record = folder / "client" / ("session-" + name)
        first = record.read_bytes()
        path.down_only = True
        watcher.stdin.write(b"q")
        time.sleep(0.5)
        path.mute = True
        time.sleep(9.5)
        assert server.poll() is None, "premature loss of final state"
        path.down_only = path.mute = False
        start = time.monotonic()
        frame(watcher, label + b"FINAL", 20)
        ms = round((time.monotonic() - start) * 1000, 2)
        assert (
            watcher.wait(timeout=10)
            == relay.wait(timeout=10)
            == server.wait(timeout=10)
            == 0
        )
        assert not record.exists() and first
        trace = server.stdout.read().split()
        assert b"final=ok" in trace and b"temporal_v4=1" in trace
        print(
            json.dumps(
                {"restored_ms": ms, "recovered_final_screen": True, "final": "ok"}
            )
        )


if __name__ == "__main__":
    main(sys.argv[1:])
