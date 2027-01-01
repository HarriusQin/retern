"""One disposable ET server. The bootstrap SSH pipe owns its lifetime."""

import contextlib
import os
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


def helpers(fifo):
    # The detached helper can survive its client and supervisor. Only act on
    # our own randomly named control socket. Never emit command arguments.
    rows = sp.check_output(
        ["ps", "-U", str(os.getuid()), "-o", "pid=,comm="], text=True
    )
    for line in rows.splitlines():
        parts = line.split(None, 1)
        if len(parts) != 2 or Path(parts[1]).name != "etterminal":
            continue
        with contextlib.suppress(sp.CalledProcessError):
            argv = sp.check_output(
                ["ps", "-ww", "-p", parts[0], "-o", "command="],
                text=True,
                stderr=sp.DEVNULL,
            ).split()
            if any(
                word == "--serverfifo=" + str(fifo)
                or (word == "--serverfifo" and argv[i + 1 : i + 2] == [str(fifo)])
                for i, word in enumerate(argv)
            ):
                yield int(parts[0])


def stop_helpers(fifo):
    for sig in (signal.SIGTERM, signal.SIGKILL):
        owned = list(helpers(fifo))
        if not owned:
            return
        for pid in owned:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, sig)
        time.sleep(0.35)


def main(ip, exe, workload):
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="tern-et-") as tmp:
        folder = Path(tmp)
        fifo = folder / "et.sock"
        (folder / "run.sh").write_text(
            workload.replace(
                "work=$(mktemp -d)", 'work=$(mktemp -d "' + tmp + '/app.XXXXXXXX")', 1
            )
        )
        (folder / "empty.cfg").touch()
        with socket.socket() as s:
            s.bind((ip, 0))
            port = s.getsockname()[1]
        proc = sp.Popen(
            [
                exe,
                "--port",
                str(port),
                "--bindip",
                ip,
                "--serverfifo",
                str(fifo),
                "--logdir",
                tmp,
                "--pidfile",
                str(folder / "et.pid"),
                "--cfgfile",
                str(folder / "empty.cfg"),
                "--disconnect-timeout",
                "1",
                "--telemetry=false",
            ],
            stdin=sp.DEVNULL,
            stdout=sp.DEVNULL,
            stderr=sp.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 6
            while (
                proc.poll() is None
                and not fifo.exists()
                and time.monotonic() < deadline
            ):
                time.sleep(0.03)
            if proc.poll() is not None or not fifo.exists():
                raise RuntimeError("ET did not create its private socket")
            print(port, tmp, flush=True)
            # If the harness exits, stdin sees EOF. Bound orphan lifetime too.
            select.select([sys.stdin], [], [], 90)
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except sp.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            stop_helpers(fifo)


if __name__ == "__main__":
    main(*sys.argv[1:])
