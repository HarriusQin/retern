"""Real-clock cut of the ReTern UDP path only. Does not change system networking."""

import argparse
import json
import os
import re
import shlex
import signal
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, PROGRAM, PathSwitch, frame, identity, line, stop

SSH = ["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "--"]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("remote", nargs="*", help="SSH host, server IPv4, remote repo")
    p.add_argument("--seconds", type=float, default=12)
    p.add_argument("--pool", action="store_true")
    p.add_argument(
        "--reverse",
        action="store_true",
        help="run client on remote host, use local IPv4",
    )
    p.add_argument("--peer", action="store_true", help=argparse.SUPPRESS)
    p.add_argument("--pause", action="store_true", help="suspend the test relay only")
    p.add_argument("--expiry", action="store_true")
    p.add_argument("--migrate", action="store_true")
    p.add_argument("--client", default=EXE)
    p.add_argument("--server", default="target/release/reternd")
    p.add_argument("--forever", action="store_true")
    p.add_argument("--status-check", action="store_true")
    a = p.parse_args()
    assert len(a.remote) in (0, 3)
    if not 10 <= a.seconds <= 31_535_840:
        p.error(
            "choose at least 10 seconds to exceed QUIC idle timeout, up to one year minus the grace period"
        )
    assert not a.expiry or not (a.pause or a.forever)
    remote = bool(a.remote)
    name = f"outage-{os.getpid()}"
    count = 2 if a.pool else 1
    with ExitStack() as scope:
        root = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        client = root / "client"

        def launch(cmd, home=client, stderr=None):
            env = dict(
                os.environ,
                RETERN_HOME=str(home),
                TERN_HOME=str(home),
                TERN_SESSION_V4="1",
                TERN_SESSION_V1="0",
            )
            proc = sp.Popen(
                cmd, env=env, stderr=stderr, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0
            )
            scope.callback(stop, proc)
            return proc

        if remote:
            host, ip, directory = a.remote
        else:
            ip = "127.0.0.1"
        if a.reverse:
            args = [
                "python3",
                "-u",
                "scripts/outage_test.py",
                "--peer",
                "--seconds",
                str(a.seconds),
                "--client",
                a.client,
            ]
            args += [
                "--" + f.replace("_", "-")
                for f in (
                    "pool",
                    "pause",
                    "expiry",
                    "migrate",
                    "forever",
                    "status_check",
                )
                if getattr(a, f)
            ]
            worker = launch(
                [*SSH, host, "cd " + shlex.quote(directory) + " && " + shlex.join(args)]
            )
            own = line(worker).decode().strip()
            assert re.fullmatch(r"[0-9a-f]{64}\.[0-9a-f]{64}", own)
        else:
            own = identity(client)
        if a.peer:
            print(own, flush=True)
            ticket = input().split()
        else:
            ttl = 3 if a.expiry else 0 if a.forever else int(a.seconds) + 160
            srv = ["serve-pool" if a.pool else "serve-session", ip + ":0", own]
            if a.pool:
                srv.append(str(count))
            # The server's own monotonic clock proves A predated recovery.
            # A repeated or late A would make the exact AB prefix impossible.
            program = PROGRAM.replace(
                "tty.setraw(0)", "ttu=time.monotonic(); tty.setraw(0)"
            ).replace(
                "    os.write(1,ch)",
                '    os.write(1,b"?" if ch==b"A" and time.monotonic()-ttu>=5 else ch)',
            )
            assert 'b"?"' in program
            srv += ["--ttl", str(ttl), "--", "python3", "-u", "-c", program]
            if remote and not a.reverse:
                setup = (
                    "set -eu; export PATH=/opt/homebrew/bin:$PATH; export TERN_SESSION_V4=1; "
                    'unset RETERN_HOME; export TERN_HOME="$(mktemp -d)"; trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; '
                )
                server = launch(
                    [*SSH, host, setup + shlex.join([directory + "/" + a.server, *srv])]
                )
            else:
                server = launch([a.server, *srv], root / "server")
            serving = line(server)
            if a.reverse:
                worker.stdin.write(serving)
                metrics = json.loads(line(worker, a.seconds + 110))
                assert worker.wait(timeout=10) == server.wait(timeout=20) == 0
                print(json.dumps(metrics), flush=True)
                return
            ticket = serving.decode().split()
        tag, addr, pin = ticket
        assert tag == "SERVING"
        ip, port = addr.rsplit(":", 1)
        path = PathSwitch((ip, int(port)))
        scope.callback(path.close)
        addr = "127.0.0.1:" + str(path.down.getsockname()[1])
        errors = scope.enter_context(tempfile.TemporaryFile())
        agent = launch(
            [a.client, "open-pool" if a.pool else "open", name, addr, pin],
            stderr=errors if a.expiry else None,
        )
        names = [f"{name}-{i + 1}" for i in range(count)] if a.pool else [name]
        for _ in names:
            assert line(agent) == b"LISTENING\n"
        watches = [launch([a.client, "watch", n]) for n in names]
        labels = [re.search(rb"READY-\d+:", frame(w, b"READY-"))[0] for w in watches]
        assert len(watches) == len(labels) == len(set(labels)) == count
        record = client / ("session-" + name)
        initial = record.read_bytes()
        cut = time.monotonic()
        print(
            f"cut {sys.platform} slots={count} seconds={a.seconds} at {time.time():.3f}",
            file=sys.stderr,
            flush=True,
        )
        # Lose confirmation of A and completely suppress B. A new external
        # port on recovery also tests a NAT mapping change.
        path.down_only = True
        for w in watches:
            w.stdin.write(b"A")
        time.sleep(0.4)
        path.mute = True
        if a.pause:
            os.kill(agent.pid, signal.SIGSTOP)
        for w in watches:
            w.stdin.write(b"B")
        before = path.tx
        try:
            while time.monotonic() - cut < a.seconds:
                if agent.poll() is not None:
                    break
                time.sleep(min(1, max(0.001, a.seconds - (time.monotonic() - cut))))
        finally:
            if a.pause and agent.poll() is None:
                os.kill(agent.pid, signal.SIGCONT)
        elapsed = time.monotonic() - cut
        info = {
            "client": sys.platform,
            "slots": count,
            "cut_s": round(elapsed, 2),
            "paused": a.pause,
            "offline_up_B": path.tx - before,
            "migrate": a.migrate,
        }
        if a.expiry:
            result = agent.wait(timeout=30)
            errors.seek(0)
            assert result != 0 and record.exists() and time.monotonic() - cut >= 11
            assert b"remote retention window elapsed" in errors.read()
            if not a.peer:
                assert server.wait(timeout=12) == 0
            print(json.dumps({**info, "expired": True}), flush=True)
            return
        assert agent.poll() is None, (
            f"relay abandoned active session after {elapsed:.1f}s"
        )
        assert elapsed >= a.seconds
        if a.status_check and not a.pause:
            for n in names:
                assert b"retrying=1" in line(launch([a.client, "status", n]))
            info["observed_retry"] = True
        path.stop.set()
        path.thread.join(2)
        assert not path.thread.is_alive()
        old = path.up
        path.up = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        path.up.connect(path.peer)
        assert path.up.getsockname()[1] != old.getsockname()[1]
        old.close()
        path.stop.clear()
        path.thread = threading.Thread(target=path.run, daemon=True)
        start = time.monotonic()
        path.mute = path.down_only = False
        path.thread.start()
        if a.migrate:
            line(launch([a.client, "migrate", names[0]]))
        for w, label in zip(watches, labels):
            frame(w, label + b"AB", 65)
        info["early_write_verified"] = a.seconds >= 6
        info["restored_ms"] = round(1000 * (time.monotonic() - start), 2)
        assert record.read_bytes() != initial
        for i, (w, label) in enumerate(zip(watches, labels)):
            key = bytes([67 + i])
            w.stdin.write(key)
            frame(w, label + b"AB" + key)
            w.stdin.write(b"q")
        for w in watches:
            assert w.wait(timeout=12) == 0
        assert agent.wait(timeout=12) == 0 and not record.exists()
        if not a.peer:
            assert server.wait(timeout=12) == 0
        print(
            json.dumps(
                {
                    **info,
                    "rotated": True,
                    "same_pty": True,
                    "ordered": True,
                    "new_port": True,
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
