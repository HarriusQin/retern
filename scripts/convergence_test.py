"""Compare native attachment costs, multiplexing and mixed-version behavior."""

import json
import os
import re
import statistics
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack

from session_test import EXE, PROGRAM, PathSwitch, frame, line, stop

OLD = "target/converge/retern-old"


def run(old_server=False, old_client=False, bench=False):
    server = OLD if old_server else EXE
    client = OLD if old_client else EXE
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        envs = [
            dict(os.environ, RETERN_HOME=tmp + s) for s in ("/host", "/guest", "/extra")
        ]
        name = "unify-" + str(os.getpid())
        other = name + "-b"

        def call(*args, who=0, fail=False):
            result = sp.run(
                [server if not who else client, *args],
                env=envs[who],
                check=False,
                input=b"",
                capture_output=True,
                timeout=10,
            )
            assert (result.returncode != 0) == fail, (
                args[:2],
                result.returncode,
                result.stderr[:300],
            )
            return result.stdout.decode().strip()

        def view(target, who=1, op="attach"):
            args = [op] if op else []
            p = sp.Popen(
                [server if not who else client, *args, target, "--watch"],
                env=envs[who],
                stdin=sp.PIPE,
                stdout=sp.PIPE,
                stderr=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, p)
            return p

        def create(label):
            call("new", label, "-d", "--", sys.executable, "-u", "-c", PROGRAM)
            stack.callback(
                sp.run,
                [server, "stop", label],
                env=envs[0],
                capture_output=True,
                timeout=7,
            )

        create(name)
        if "--crash" in sys.argv:
            call("identity")
            router = sp.Popen(
                [server, "__broker"], env=envs[0], stdout=sp.PIPE, stdin=sp.DEVNULL
            )
            stack.callback(stop, router)
            assert line(router) == b"READY network\n"
        _, addr, pin = call("share", name, "localhost:0").split()
        guest = call("identity", who=1)
        call("grant", name, guest, "control")

        def proxy():
            ip, port = addr.rsplit(":", 1)
            p = PathSwitch((ip, int(port)))
            stack.callback(p.close)
            return p

        def add(alias, path):
            call(
                "peer",
                "add",
                alias,
                "127.0.0.1:" + str(path.down.getsockname()[1]),
                pin,
                who=1,
            )

        def label(p):
            return re.search(rb"READY-\d+:", frame(p, b"READY-"))[0]

        if bench:
            path = proxy()
            add("test", path)
            windows = []
            costs = []
            for n in range(4):
                alias = "test"
                if n and old_client:
                    alias = "test" + str(n)
                    path = proxy()
                    add(alias, path)
                before = path.tx + path.rx
                start = time.monotonic()
                window = view(alias + ":" + name)
                label(window)
                costs.append(
                    [
                        round((time.monotonic() - start) * 1000, 2),
                        path.tx + path.rx - before,
                    ]
                )
                windows.append(window)
                time.sleep(0.08)
            keys = []
            for i in range(30):
                t = time.monotonic_ns()
                windows[0].stdin.write(b"a")
                frame(windows[0], b"a" * (i + 1))
                keys.append((time.monotonic_ns() - t) / 1e6)
            print(
                json.dumps(
                    {
                        "legacy": old_server,
                        "open_ms_udp_bytes": costs,
                        "echo_ms": round(statistics.median(keys), 3),
                    }
                ),
                flush=True,
            )
            return
        path = proxy()
        add("test", path)
        first = "test:" + name
        if old_client or old_server:
            a = view(first)
            text = label(a)
            a.stdin.write(b"O")
            frame(a, text + b"O")
            a.stdin.write(b"q")
            assert a.wait(timeout=6) == 0
            print(
                json.dumps(
                    {"old_server": old_server, "old_client": old_client, "echo": True}
                ),
                flush=True,
            )
            return
        if "--client-crash" in sys.argv:
            router = sp.Popen(
                [client, "__broker"], env=envs[1], stdout=sp.PIPE, stdin=sp.DEVNULL
            )
            stack.callback(stop, router)
            assert line(router) == b"READY network\n"
            a = view(first, op="")
            left = label(a)
            a.stdin.write(b"A")
            frame(a, left + b"A")
            router.kill()
            router.wait(timeout=4)
            frame(a, left + b"A", timeout=18)
            a.stdin.write(b"B")
            frame(a, left + b"AB")
            a.stdin.write(b"q")
            assert a.wait(timeout=7) == 0
            print(json.dumps({"client_router_crash": True, "pty_preserved": True}))
            return
        if "--crash" in sys.argv:
            local = view(name, who=0)
            text = label(local)
            guest_view = view(first, op="takeover")
            frame(guest_view, text)
            guest_view.stdin.write(b"A")
            frame(local, text + b"A")
            router.kill()
            router.wait(timeout=3)
            time.sleep(0.5)
            resumed = view(name, who=0, op="takeover")
            frame(resumed, text + b"A")
            resumed.stdin.write(b"B")
            frame(guest_view, text + b"AB", timeout=35)
            guest_view.stdin.write(b"X")
            time.sleep(0.25)
            resumed.stdin.write(b"C")
            frame(guest_view, text + b"ABC")
            resumed.stdin.write(b"q")
            assert guest_view.wait(timeout=8) == 0
            print(
                json.dumps(
                    {
                        "router_crash": True,
                        "pty_preserved": True,
                        "old_controller_fenced": True,
                    }
                )
            )
            return
        create(other)
        assert call("share", other, addr).split()[1:] == [addr, pin]
        a = view(first, op="")
        left = label(a)
        second = "test:" + other
        call("attach", second, "--watch", who=1, fail=True)
        call("attach", "test:missing", "--watch", who=1, fail=True)
        call("grant", other, guest, "control")
        b = view(second)
        right = label(b)
        assert left != right
        a.stdin.write(b"A")
        b.stdin.write(b"B")
        frame(a, left + b"A")
        frame(b, right + b"B")
        if "--rebind" in sys.argv:
            call("unshare", name)
            call("unshare", other)
            assert call("share", name, addr).split()[1:] == [addr, pin]
            call("attach", first, "--watch", who=1, fail=True)
            call("grant", name, guest, "read")
            c = view(first)
            frame(c, left + b"A")
            print(json.dumps({"same_port_rebind": True, "old_grants_cleared": True}))
            return
        call("status", "test:missing", who=1, fail=True)
        info = call("status", first, who=1)
        assert (
            "protocol=retern/2" in info
            and "attachments=2" in info
            and "connections=1" in info
        ), info
        observer = view(other, who=0, op="")
        frame(observer, right + b"B")
        call("revoke", name, guest)
        assert a.wait(timeout=6) != 0
        b.stdin.write(b"C")
        frame(observer, right + b"BC")
        call("unshare", name)
        call("stop", name)
        b.stdin.write(b"D")
        frame(b, right + b"BCD")
        assert "attachments=1" in call("status", second, who=1)
        b.stdin.write(b"q")
        assert b.wait(timeout=7) == observer.wait(timeout=7) == 0
        print(
            json.dumps(
                {
                    "one_port": True,
                    "one_connection": True,
                    "isolated_revocation": True,
                    "second_survives_stop": True,
                }
            )
        )


if __name__ == "__main__":
    if {"--crash", "--client-crash", "--rebind"}.intersection(sys.argv):
        run()
    elif "--bench" in sys.argv:
        for _ in range(3):
            for legacy in (True, False):
                run(legacy, legacy, True)
    else:
        run()
        run(old_server=True)
        run(old_client=True)
