"""Exercise named PTYs, distinct identities, handoff, revocation and cleanup."""

import os
import re
import socket
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from session_test import EXE, PROGRAM, frame, stop


def main():
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        name = "desk-" + str(os.getpid())
        root = Path(tmp)

        def env(who):
            return dict(os.environ, RETERN_HOME=str(root / who))

        def call(*args, who="local", ok=True):
            p = sp.run(
                [EXE, *args],
                env=env(who),
                capture_output=True,
                input=b"",
                timeout=10,
                check=False,
            )
            assert (p.returncode == 0) == ok, (args[:2], p.returncode, p.stderr)
            return p.stdout.strip().decode()

        def view(*args, who="local", mode="attach"):
            p = sp.Popen(
                [EXE, mode, *args, "--watch"],
                env=env(who),
                stdin=sp.PIPE,
                stdout=sp.PIPE,
                stderr=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, p)
            return p

        def finish(name):
            sp.run(
                [EXE, "stop", name],
                env=env("local"),
                capture_output=True,
                timeout=5,
                check=False,
            )

        cmd = ["--", sys.executable, "-u", "-c", PROGRAM]
        call("new", "-" + name, "-d", "--", "/usr/bin/true", ok=False)
        call("new", name, "-d", *cmd)
        stack.callback(finish, name)
        assert name in call("ls") and not (root / "local" / "identity").exists()
        assert "listen=local" in call("status", name)
        call("new", name, "-d", *cmd, ok=False)
        a = view(name)
        label = re.search(rb"READY-\d+:", frame(a, b"READY-"))[0]
        a.stdin.write(b"A")
        frame(a, label + b"A")
        b = view(name, "--readonly")
        frame(b, label + b"A")
        b.stdin.write(b"X")
        a.stdin.write(b"!")
        a.stdin.close()
        assert a.wait(timeout=5) == 0
        stop(b)
        time.sleep(0.6)
        a = view(name)
        text = label + b"A!BACKGROUND"
        frame(a, text)
        print(
            "unix: detach, background output, reattach and readonly passed", flush=True
        )
        if "--local" in sys.argv:
            a.stdin.write(b"q")
            assert a.wait(timeout=5) == 0
            return

        call("takeover", name, ok=False)  # a pipe is not an interactive terminal
        assert "writer=local" in call("status", name)
        addr = call("share", name, "localhost:0").split()[1]
        server = call("identity")
        mobile = call("identity", who="mobile")
        tablet = call("identity", who="tablet")
        for dev in ("mobile", "tablet"):
            call("peer", "add", "home", addr, server, who=dev)
        remote = "home:" + name
        call("attach", remote, "--watch", who="mobile", ok=False)
        call("peer", "add", "bad", addr, tablet, who="mobile")
        call("peer", "add", "home", addr, tablet, who="mobile", ok=False)
        call("grant", name, mobile, "read")
        call("attach", "bad:" + name, "--watch", who="mobile", ok=False)
        call("attach", "home:x", "--watch", who="mobile", ok=False)
        call("grant", name, tablet, "control")
        assert mobile in call("devices", name)
        guest = view(remote, who="mobile")
        frame(guest, text)
        call("takeover", remote, "--watch", who="mobile", ok=False)
        observers = [view(remote, who="mobile") for _ in range(7)]
        for extra in observers:
            frame(extra, text)
        call("attach", remote, "--watch", who="mobile", ok=False)
        for extra in observers:
            stop(extra)
        guest.stdin.write(b"Z")
        passive = view(remote, who="tablet")
        frame(passive, text)
        passive.stdin.write(b"X")
        a.stdin.write(b"B")
        text += b"B"
        for p in (guest, passive, a):
            frame(p, text)
        new = view(remote, who="tablet", mode="takeover")
        frame(new, text)
        a.stdin.write(b"X")
        new.stdin.write(b"C")
        text += b"C"
        for p in (guest, passive, a, new):
            frame(p, text)
        call("revoke", name, mobile)
        assert guest.wait(timeout=5) != 0
        call("attach", remote, "--watch", who="mobile", ok=False)
        call("grant", name, tablet, "read")
        assert "writer=none" in call("status", name)
        new.stdin.write(b"X")
        call("takeover", remote, "--watch", who="tablet", ok=False)
        local = view(name, mode="takeover")
        frame(local, text)
        new.stdin.write(b"X")
        local.stdin.write(b"D")
        text += b"D"
        for p in (local, new, passive, a):
            frame(p, text)
        call("revoke", name, tablet)
        for p in (passive, new):
            assert p.wait(timeout=5) != 0
        call("grant", name, tablet, "read")
        spectator = view(remote, who="tablet")
        frame(spectator, text)
        call("unshare", name)
        assert spectator.wait(timeout=5) != 0
        assert not call("devices", name)
        assert "listen=local" in call("status", name)
        addr = call("share", name, "localhost:0").split()[1]
        call("peer", "remove", "home", who="tablet")
        call("peer", "add", "home", addr, server, who="tablet")
        call("attach", remote, "--watch", who="tablet", ok=False)
        call("grant", name, tablet, "control")
        final = view(remote, who="tablet", mode="takeover")
        frame(final, text)
        final.stdin.write(b"q")
        for p in (local, a, final):
            assert p.wait(timeout=6) == 0, (p.args, p.stderr.read())
        print(
            "quic: independent devices, takeover both ways, revocation and EOF passed"
        )

        name = "slow-" + str(os.getpid())
        # Force backpressure on an observer and inject unsolicited raw
        # key and resize records from both a reader and a former writer.
        stress = r"""
import base64,os,tty,time
tty.setraw(0)
os.write(1,b"START")
while ch:=os.read(0,1):
    if ch==b"q": break
    if ch==b"X" or os.get_terminal_size(0)!=(96,24): break
    if ch==b"!":
        for _ in range(190):
            os.write(1,b"\x1b[H"+base64.b64encode(os.urandom(1550)))
            time.sleep(.012)
        os.write(1,b"\x1b[HFINISHED")
    else: os.write(1,ch)
"""
        call("new", name, "-d", "--", sys.executable, "-u", "-c", stress)
        stack.callback(finish, name)

        def raw(mode):
            sock = stack.enter_context(socket.socket(socket.AF_UNIX))
            sock.settimeout(3)
            sock.connect(f"/tmp/tern-{os.geteuid()}/{name}.sock")
            sock.sendall(b"@\0\1" + mode)
            assert sock.recv(1) == (b"W" if mode == b"T" else b"R")
            return sock

        old, reader = raw(b"T"), raw(b"R")
        fast = view(name, mode="takeover")
        frame(fast, b"START")
        slow = view(name, "--readonly")
        frame(slow, b"START")
        for sock in (old, reader):
            sock.sendall(b"\x03\x00\x30\x00\x0c\x02\x00\x01X")
        time.sleep(0.15)
        fast.stdin.write(b"!")
        frame(fast, b"FINISHED", 10)
        fast.stdin.write(b"A")
        frame(fast, b"FINISHEDA")
        frame(slow, b"FINISHEDA")
        for sock in (old, reader):
            sock.close()
        fast.stdin.write(b"q")
        assert fast.wait(timeout=6) == slow.wait(timeout=6) == 0
        print(
            "slow reader caught up, blocked sockets isolated, stale keys and resizes rejected"
        )

        name = "blocked-" + str(os.getpid())
        # Keep the slave alive without draining input. Closing an overloaded
        # writer must still release the lease without waiting on the slave.
        blocked = "import time,tty;tty.setraw(0);print('WAITING');time.sleep(60)"
        call("new", name, "-d", "--", sys.executable, "-u", "-c", blocked)
        stack.callback(finish, name)
        watcher = view(name, "--readonly")
        frame(watcher, b"WAITING")
        writer = raw(b"T")
        record = b"\x02\x10\x00" + b"B" * 4096
        writer.setblocking(False)
        sent = 0
        for _ in range(80):
            try:
                sent += writer.send(record)
            except BlockingIOError:
                break
        assert sent > 4096
        time.sleep(0.25)
        writer.close()
        end = time.monotonic() + 2
        while "writer=none" not in call("status", name):
            assert time.monotonic() < end, "disconnected client retained blocked PTY"
            time.sleep(0.05)
        owner = view(name)
        frame(owner, b"WAITING")
        assert "writer=local" in call("status", name)
        call("stop", name)
        assert owner.wait(timeout=6) == watcher.wait(timeout=6) == 0
        print("blocked PTY released dead writer and accepted local controller")


if __name__ == "__main__":
    main()
