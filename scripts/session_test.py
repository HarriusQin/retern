"""Black-box checks for native ReTern identity and session continuity."""

import json
import os
import re
import select
import shlex
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
from contextlib import ExitStack
from pathlib import Path

import drafts

EXE = "target/release/retern"


def identity(home):
    p = sp.run(
        [EXE, "identity"],
        check=False,
        env={**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)},
        capture_output=True,
        timeout=6,
    )
    assert p.returncode == 0, "native identity unavailable"
    assert re.fullmatch(rb"[0-9a-f]{64}\.[0-9a-f]{64}\n", p.stdout)
    return p.stdout.strip().decode()


def identity_checks():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        home = root / "one"
        first = identity(home)
        assert first == identity(home) and first != identity(root / "two")
        assert home.stat().st_mode & 0o777 == 0o700
        secret = home / "identity"
        assert secret.stat().st_mode & 0o777 == 0o600
        secret.chmod(0o644)
        p = sp.run(
            [EXE, "identity"],
            check=False,
            env={**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)},
            capture_output=True,
            timeout=6,
        )
        assert p.returncode != 0 and not p.stdout
        secret.unlink()
        secret.symlink_to(root / "two" / "identity")
        p = sp.run(
            [EXE, "identity"],
            check=False,
            env={**os.environ, "RETERN_HOME": str(home), "TERN_HOME": str(home)},
            capture_output=True,
            timeout=6,
        )
        assert p.returncode != 0 and not p.stdout


PROGRAM = r"""
import os,tty,time,threading
tty.setraw(0)
os.write(1,b"READY-"+str(os.getpid()).encode()+b":")
def later():
    time.sleep(.4)
    os.write(1,b"BACKGROUND")
while ch:=os.read(0,1):
    if ch==b"!": threading.Thread(target=later).start()
    if ch==b"q": break
    os.write(1,ch)
"""


def line(p, timeout=10):
    if not select.select([p.stdout], [], [], timeout)[0]:
        raise TimeoutError("missing peer response from " + p.args[1])
    data = p.stdout.readline()
    if not data:
        raise RuntimeError("peer exited early, status " + str(p.poll()))
    return data


def frame(p, word, timeout=12):
    end = time.monotonic() + timeout
    while True:
        l = line(p, max(0, end - time.monotonic()))
        assert l.startswith(b"FRAME ")
        text = bytes.fromhex(l.decode().split(" ", 2)[2])
        if word in text:
            return text


def stop(p):
    if p.poll() is None:
        p.terminate()
        try:
            p.wait(timeout=3)
        except sp.TimeoutExpired:
            p.kill()
            p.wait(timeout=3)
    for f in (p.stdin, p.stdout):
        if f:
            f.close()


class PathSwitch:
    """Cut the complete UDP path. Keep the same public address across reconnects."""

    def __init__(self, remote):
        self.peer = remote
        self.down = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.up = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.down.bind(("127.0.0.1", 0))
        self.up.connect(remote)
        self.stop = threading.Event()
        self.mute = False
        self.down_only = False
        self.tx = self.rx = 0
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def close(self):
        self.stop.set()
        self.thread.join(1)
        self.up.close()
        self.down.close()

    def run(self):
        client = None
        while not self.stop.is_set():
            for s in select.select([self.down, self.up], [], [], 0.05)[0]:
                try:
                    data, src = s.recvfrom(65536)
                except ConnectionRefusedError:
                    continue
                if s == self.down:
                    self.tx += len(data)
                    client = src
                    if not self.mute:
                        try:
                            self.up.send(data)
                        except ConnectionRefusedError:
                            continue
                elif client is not None:
                    self.rx += len(data)
                    if not self.mute and not self.down_only:
                        self.down.sendto(data, client)


def scenario(
    remote,
    cut=False,
    editor=False,
    expiry=False,
    draft=None,
    cache=None,
    lost_welcome=False,
):
    with ExitStack() as stack:
        tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        cli = tmp / "client"
        name = "sess-" + str(os.getpid())
        own = identity(cli)
        other = identity(tmp / "wrong")

        def launch(args, env=None):
            p = sp.Popen(args, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0, env=env)
            stack.callback(stop, p)
            return p

        def local(*args):
            return launch(
                [os.environ.get("TERN_TEST_CLIENT", EXE), *args],
                {**os.environ, "RETERN_HOME": str(cli), "TERN_HOME": str(cli)},
            )

        ttl = "2" if expiry else "35"
        cmd = (
            ["nvim", "-u", "NONE", "-i", "NONE", "-n"]
            if editor
            else ["python3", "-u", "-c", PROGRAM]
        )
        if draft:
            if not remote:
                raise ValueError("draft tests require a disposable remote workspace")
            cmd = shlex.split(drafts.COMMANDS[draft])
            editor = True
        if remote:
            host, ip, directory = remote
            command = shlex.join(
                [
                    directory + "/" + EXE,
                    "serve-session",
                    ip + ":0",
                    own,
                    "--ttl",
                    ttl,
                    "--",
                    *cmd,
                ]
            )
            setup = 'set -eu; export PATH=/opt/homebrew/bin:$PATH; unset RETERN_HOME; export TERN_HOME="$(mktemp -d)"; trap \'rm -rf -- "$TERN_HOME"\' EXIT; cd "$TERN_HOME"; '
            if draft:
                setup = (
                    drafts.SETUP + 'unset RETERN_HOME; export TERN_HOME="$work/tern"\n'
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
                    setup + command,
                ]
            )
        else:
            server = launch(
                [EXE, "serve-session", "127.0.0.1:0", own, "--ttl", ttl, "--", *cmd],
                {
                    **os.environ,
                    "RETERN_HOME": str(tmp / "host"),
                    "TERN_HOME": str(tmp / "host"),
                },
            )
        ready, addr, pin = line(server).decode().split()
        assert ready == "SERVING"
        ip, port = addr.rsplit(":", 1)
        if not editor and not expiry:
            for bad in (other, pin.split(".")[0] + "." + other.split(".")[1]):
                assert local("open", name, addr, bad).wait(timeout=10) != 0
            assert (
                sp.run(
                    [EXE, "open", name, addr, pin],
                    check=False,
                    env={
                        **os.environ,
                        "RETERN_HOME": str(tmp / "wrong"),
                        "TERN_HOME": str(tmp / "wrong"),
                    },
                    timeout=10,
                ).returncode
                != 0
            )
            assert server.poll() is None
        path = PathSwitch((ip, int(port)))
        stack.callback(path.close)
        addr = "127.0.0.1:" + str(path.down.getsockname()[1])
        start = time.monotonic()
        agent = local("open", name, addr, pin)
        assert line(agent) == b"LISTENING\n"
        watch = local("watch", name)
        if draft:

            def wait_for(predicate):
                deadline = time.monotonic() + 15
                while True:
                    value = (
                        frame(watch, b"", max(0, deadline - time.monotonic()))
                        .decode()
                        .replace(chr(160), " ")
                    )
                    if predicate(value):
                        return value

            drafts.ready(draft, wait_for, watch.stdin.write)
        else:
            data = frame(watch, b"~" if editor else b"READY-")
        ms = lambda t: round(1000 * (time.monotonic() - t), 2)
        metrics = {
            "app": draft or ("nvim" if editor else "echo"),
            "open_ms": ms(start),
            "open_udp_B": path.tx + path.rx,
        }
        pathfile = cli / ("session-" + name)
        assert pathfile.stat().st_mode & 0o777 == 0o600
        original = pathfile.read_bytes()
        if expiry:
            agent.terminate()
            agent.wait(timeout=3)
            assert server.wait(timeout=15) == 0
            assert local("resume", name).wait(timeout=12) != 0
            print(json.dumps({"ttl": 2, "expired": True}), flush=True)
            return
        prefix = b"" if editor else re.search(rb"READY-\d+:", data)[0]
        watch.stdin.write(
            b"TERN-CONTINUE" if draft else b"iTERN-CONTINUE" if editor else b"a!"
        )
        frame(watch, b"TERN-CONTINUE" if editor else prefix + b"a!")
        agent.kill()
        agent.wait(timeout=3)
        watch.wait(timeout=3)
        time.sleep(0.65)
        if cache:
            public = cli / ("peer-" + pin)
            verified = public.read_bytes()
            assert len(verified) == 1986 and public.stat().st_mode & 0o777 == 0o600
            if cache == "missing":
                public.unlink()
            else:
                public.write_bytes(bytes([verified[0] ^ 1]) + verified[1:])
        if lost_welcome:
            # The fast client durably journals both grants before it can send.
            # On a remote path cut only the return leg during that RTT.
            pending = local("resume", name)
            deadline = time.monotonic() + 5
            while (
                pathfile.stat().st_size == len(original) and time.monotonic() < deadline
            ):
                time.sleep(0.001)
            path.down_only = True
            time.sleep(0.45)
            pending.kill()
            pending.wait(timeout=3)
            assert pathfile.stat().st_size == len(original) + 56
            path.down_only = False
        before = path.rx + path.tx
        start = time.monotonic()
        agent = local("resume", name)
        assert line(agent) == b"LISTENING\n"
        watch = local("watch", name)
        base = b"TERN-CONTINUE" if editor else prefix + b"a!BACKGROUND"
        frame(watch, base)
        metrics.update(resume_ms=ms(start), resume_udp_B=path.tx + path.rx - before)
        assert pathfile.read_bytes() != original
        if cache:
            assert public.read_bytes() == verified
            metrics["cache_repaired"] = cache
        if lost_welcome:
            record = pathfile.read_bytes()
            assert (
                len(record) == len(original)
                and int.from_bytes(record[-40:-32], "big") == 3
            )
            metrics["lost_welcome_recovered"] = True
        if "TERN_TEST_CLIENT" in os.environ:
            metrics["other_client"] = True
        if not editor:
            stale = cli / ("session-" + name + "-old")
            stale.write_bytes(original)
            stale.chmod(0o600)
            assert local("resume", name + "-old").wait(timeout=8) != 0
            metrics["stale_denied"] = True
        watch.stdin.write(b"b")
        frame(watch, base + b"b")
        if cut:
            committed = pathfile.read_bytes()
            # Lose an already applied key's ACK, or the key itself.
            path.down_only = not editor
            path.mute = editor
            watch.stdin.write(b"c")
            time.sleep(0.4)
            path.mute = True
            time.sleep(9.6)
            start = time.monotonic()
            path.down_only = False
            path.mute = False
            frame(watch, base + b"bc", 20)
            metrics["restored_ms"] = ms(start)
            assert pathfile.read_bytes() != committed, "QUIC session was never renewed"
            metrics["rotated_after_cut"] = True
            watch.stdin.write(b"d")
            frame(watch, base + b"bcd")
        if draft:
            for _ in range(4):
                if watch.poll() is not None:
                    break
                watch.stdin.write(b"\x03")
                time.sleep(0.35)
        else:
            watch.stdin.write(b"\x1b:qa!\r" if editor else b"q")
        assert agent.wait(timeout=12) == 0
        assert server.wait(timeout=12) == 0
        assert not pathfile.exists()
        print(json.dumps(metrics), flush=True)


if __name__ == "__main__":
    identity_checks()
    remote = [s for s in sys.argv[1:] if not s.startswith("--")]
    scenario(
        remote,
        cut="--cut" in sys.argv,
        editor="--nvim" in sys.argv,
        expiry="--expiry" in sys.argv,
        cache=next(
            (k for k in ("missing", "wrong") if "--cache-" + k in sys.argv), None
        ),
        lost_welcome="--lost-welcome" in sys.argv,
        draft=next((k for k in drafts.COMMANDS if "--" + k in sys.argv), None),
    )
