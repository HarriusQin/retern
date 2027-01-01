"""Exercise pinned native multiplexing on loopback or a disposable SSH host."""

import json
import os
import re
import shlex
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, PROGRAM, PathSwitch, frame, identity, line, stop


def scenario(remote, cut=False, expiry=False, bench=None, eof_cut=False):
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        client = root / "client"
        own, wrong = identity(client), identity(root / "other")
        name = f"pool-{os.getpid()}"
        count = bench or 2
        names = [f"{name}-{i + 1}" for i in range(count)]

        def launch(args, home=None):
            env = (
                {**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)}
                if home
                else None
            )
            p = sp.Popen(args, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0, env=env)
            stack.callback(stop, p)
            return p

        def local(*args):
            return launch([EXE, *args], client)

        ttl = "2" if expiry else "35"
        ip = remote[1] if remote else "127.0.0.1"
        args = [
            "serve-pool",
            ip + ":0",
            own,
            str(count),
            "--ttl",
            ttl,
            "--",
            "python3",
            "-u",
            "-c",
            PROGRAM.replace(
                'if ch==b"q": break', 'if ch==b"q": os.write(1, b"FINAL"); break'
            )
            if eof_cut
            else PROGRAM,
        ]
        if remote:
            host, _, directory = remote
            setup = (
                "set -eu; export PATH=/opt/homebrew/bin:$PATH; "
                'unset RETERN_HOME; export TERN_HOME="$(mktemp -d)"; '
                'trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; '
            )
            server = launch(
                [
                    "ssh",
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "--",
                    host,
                    setup + shlex.join([directory + "/" + EXE, *args]),
                ]
            )
        else:
            server = launch([EXE, *args], root / "host")
        ready, addr, pin = line(server).decode().split()
        assert ready == "SERVING"
        ip, port = addr.rsplit(":", 1)
        if not bench:
            bad = pin.split(".")[0] + "." + wrong.split(".")[1]
            assert local("open-pool", name, addr, bad).wait(timeout=10) != 0
            assert (
                launch([EXE, "open-pool", name, addr, pin], root / "other").wait(
                    timeout=10
                )
                != 0
            )
            assert local("open", name, addr, pin).wait(timeout=10) != 0
        path = PathSwitch((ip, int(port)))
        stack.callback(path.close)
        addr = "127.0.0.1:" + str(path.down.getsockname()[1])
        started = time.monotonic()
        agent = local("open-pool", name, addr, pin)
        assert [line(agent) for _ in names] == [b"LISTENING\n"] * count
        watchers = [local("watch", n) for n in names]
        labels = [re.search(rb"READY-\d+:", frame(p, b"READY-"))[0] for p in watchers]
        assert len(set(labels)) == count
        metrics = {
            "slots": count,
            "open_ms": round(1000 * (time.monotonic() - started), 2),
            "open_udp_B": path.tx + path.rx,
        }

        if bench:
            before = path.tx + path.rx
            for i, watcher in enumerate(watchers):
                watcher.stdin.write(bytes([65 + i]))
            for i, watcher in enumerate(watchers):
                frame(watcher, labels[i] + bytes([65 + i]))
            metrics["echo_udp_B"] = path.tx + path.rx - before
            for watcher in watchers:
                watcher.stdin.write(b"q")
            for watcher in watchers:
                assert watcher.wait(timeout=10) == 0
            assert agent.wait(timeout=12) == server.wait(timeout=12) == 0
            print(json.dumps(metrics), flush=True)
            return

        def ports():
            return [
                int(re.search(rb"port=(\d+)", line(local("status", n)))[1])
                for n in names
            ]

        assert local("watch", name).wait(timeout=3) != 0
        initial = ports()
        assert initial[0] == initial[1]
        migrated = line(local("migrate", names[1]))
        assert ports() == [int(re.search(rb"port=(\d+)", migrated)[1])] * 2
        assert ports()[0] != initial[0]
        assert local("watch", names[0]).wait(timeout=4) != 0
        record = client / ("session-" + name)
        old = record.read_bytes()
        if expiry:
            agent.kill()
            agent.wait(timeout=4)
            assert server.wait(timeout=15) == 0
            assert local("resume-pool", name).wait(timeout=12) != 0
            print(json.dumps({"slots": 2, "expired": True}), flush=True)
            return
        for p, key in zip(watchers, [b"X", b"YZ"]):
            p.stdin.write(key)
        labels = [labels[0] + b"X", labels[1] + b"YZ"]
        for i, p in enumerate(watchers):
            assert labels[1 - i] not in frame(p, labels[i])
        agent.kill()
        agent.wait(timeout=3)
        for p in watchers:
            p.wait(timeout=4)
        start_bytes = path.tx + path.rx
        agent = local("resume-pool", name)
        assert [line(agent) for _ in names] == [b"LISTENING\n"] * count
        watchers = [local("watch", n) for n in names]
        for p, label in zip(watchers, labels):
            frame(p, label)
        metrics["resume_udp_B"] = path.tx + path.rx - start_bytes
        current = record.read_bytes()
        assert current != old
        stale = client / ("session-" + name + "-old")
        stale.write_bytes(old)
        stale.chmod(0o600)
        assert local("resume-pool", name + "-old").wait(timeout=8) != 0
        if cut:
            path.down_only = True
            watchers[0].stdin.write(b"A")
            time.sleep(0.35)
            path.mute = True
            watchers[1].stdin.write(b"B")
            time.sleep(9.6)
            path.down_only = path.mute = False
            labels = [labels[0] + b"A", labels[1] + b"B"]
            for p, label in zip(watchers, labels):
                frame(p, label, 22)
                p.stdin.write(b"C")
                frame(p, label + b"C")
            labels = [s + b"C" for s in labels]
            assert record.read_bytes() != current
            metrics["rotated_after_cut"] = True
        if eof_cut:
            before_cut = record.read_bytes()
            # The child exits with a new final screen. Neither the final frame
            # nor the receipt can cross the blocked return path before timeout.
            path.down_only = True
            watchers[0].stdin.write(b"q")
            time.sleep(0.4)
            path.mute = True
            watchers[1].stdin.write(b"D")
            time.sleep(9.6)
            path.down_only = path.mute = False
            frame(watchers[0], labels[0] + b"FINAL", 22)
            frame(watchers[1], labels[1] + b"D", 22)
            labels[1] += b"D"
            assert record.read_bytes() != before_cut
            metrics["recovered_final_screen"] = True
        else:
            watchers[0].stdin.write(b"q")
        assert watchers[0].wait(timeout=7) == 0
        assert agent.poll() is None and server.poll() is None
        watchers[1].stdin.write(b"!")
        frame(watchers[1], labels[1] + b"!BACKGROUND")
        # A completed slot stays closed even across another rotation.
        agent.kill()
        agent.wait(timeout=4)
        watchers[1].wait(timeout=4)
        agent = local("resume-pool", name)
        assert line(agent) == b"LISTENING\n"
        assert local("watch", names[0]).wait(timeout=4) != 0
        last = local("watch", names[1])
        frame(last, labels[1] + b"!BACKGROUND")
        last.stdin.write(b"q")
        assert last.wait(timeout=10) == 0
        assert agent.wait(timeout=12) == 0
        assert server.wait(timeout=12) == 0
        assert not record.exists()
        metrics["independent_close"] = True
        print(json.dumps(metrics), flush=True)


if __name__ == "__main__":
    remote = [a for a in sys.argv[1:] if not a.startswith("--")]
    if "--bench" in sys.argv:
        for n in (1, 2, 4, 8):
            scenario(remote, bench=n)
    else:
        scenario(
            remote,
            "--cut" in sys.argv,
            "--expiry" in sys.argv,
            eof_cut="--eof-cut" in sys.argv,
        )
