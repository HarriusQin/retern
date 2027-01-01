"""Linux/Mac handoff over native QUIC. SSH is only the test harness."""

import json
import os
import re
import shlex
import statistics
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack

import drafts
from session_test import EXE, PROGRAM, PathSwitch, frame, stop


def application(app, launch, name, target):
    writer = launch(True, "attach", name, "--watch")
    if app == "nvim":
        frame(writer, b"~")
    else:

        def wait_for(predicate):
            end = time.monotonic() + 20
            while True:
                data = (
                    frame(writer, b"", max(0, end - time.monotonic()))
                    .decode()
                    .replace(chr(160), " ")
                )
                if predicate(data):
                    return data

        drafts.ready(app, wait_for, writer.stdin.write)
    prefix = b"RETERN-DRAFT"
    writer.stdin.write((b"i" if app == "nvim" else b"") + prefix)
    frame(writer, prefix)
    guest = launch(False, "takeover", target, "--watch")
    frame(guest, prefix)
    writer.stdin.write(b"X")
    guest.stdin.write(b"-HANDOFF")
    for p in (writer, guest):
        frame(p, prefix + b"-HANDOFF")
    owner = launch(True, "takeover", name, "--watch")
    frame(owner, prefix + b"-HANDOFF")
    owner.stdin.write(b"-BACK")
    for p in (writer, owner, guest):
        frame(p, prefix + b"-HANDOFF-BACK")
    if app == "nvim":
        owner.stdin.write(b"\x1b:qa!\r")
    else:
        # Clear and quit. Never submit the draft or point a client at user files.
        for _ in range(5):
            if owner.poll() is not None:
                break
            owner.stdin.write(b"\x03")
            time.sleep(0.35)
    for p in (writer, owner, guest):
        assert p.wait(timeout=8) == 0, (app, p.returncode)
    print(
        json.dumps(
            {"app": app, "remote_takeover": True, "handback": True, "submitted": False}
        ),
        flush=True,
    )


def measure(call, launch, stack, addr, peer, name, old):
    host, port = addr.rsplit(":", 1)
    opened = []
    windows = []
    samples = []
    for i in range(4):
        if i == 0 or old:
            path = PathSwitch((host, int(port)))
            stack.callback(path.close)
            alias = "p" + str(i)
            call(
                False,
                "peer",
                "add",
                alias,
                "127.0.0.1:" + str(path.down.getsockname()[1]),
                peer,
            )
        before = path.tx + path.rx
        start = time.monotonic()
        p = launch(False, "attach", alias + ":" + name, "--watch")
        windows.append(p)
        frame(p, b"READY-")
        opened.append(
            [round((time.monotonic() - start) * 1000, 2), path.tx + path.rx - before]
        )
        if i == 0:
            for j in range(45):
                start = time.monotonic()
                p.stdin.write(b"a")
                frame(p, b"a" * (j + 1))
                samples.append((time.monotonic() - start) * 1000)
        time.sleep(0.15)
    print(
        json.dumps(
            {
                "legacy": old,
                "open_ms_udp_bytes": opened,
                "single_echo_ms": round(statistics.median(samples), 3),
                "single_echo_p95_ms": round(sorted(samples)[42], 3),
            }
        ),
        flush=True,
    )
    windows[0].stdin.write(b"q")
    for p in windows:
        assert p.wait(timeout=8) == 0


def multiplex(call, launch, name, other, path):
    targets = ["desk:" + label for label in (name, other)]
    views = [launch(False, label, "--watch") for label in targets]
    prefixes = [re.search(rb"READY-\d+:", frame(p, b"READY-"))[0] for p in views]
    assert prefixes[0] != prefixes[1]

    def verify():
        status = call(False, "status", targets[0])
        assert "protocol=retern/2 connections=1 attachments=2" in status, status

    verify()
    if path:
        path.mute = True
    for p, c in zip(views, (b"A", b"B")):
        p.stdin.write(c)
    if path:
        time.sleep(11)
        path.mute = False
    for i, p in enumerate(views):
        frame(p, prefixes[i] + (b"A", b"B")[i], timeout=30)
    verify()
    for i, p in enumerate(views):
        p.stdin.write(b"C")
        frame(p, prefixes[i] + (b"AC", b"BC")[i])
    call(True, "unshare", name)
    assert views[0].wait(timeout=6) != 0
    views[1].stdin.write(b"D")
    frame(views[1], prefixes[1] + b"BCD")
    views[1].stdin.write(b"q")
    assert views[1].wait(timeout=6) == 0
    print(
        json.dumps(
            {
                "server": "mac" if path else "linux",
                "one_connection": True,
                "two_sessions": True,
                "isolated_unshare": True,
                "shared_cut": bool(path),
            }
        ),
        flush=True,
    )


def run(host, ip, directory, reverse, app=None, mux=False, bench=False, old=False):
    exe = "target/converge/retern-old" if old else EXE
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        env = dict(os.environ, RETERN_HOME=tmp)
        ssh = [
            "ssh",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "--",
            host,
        ]
        name = "handover-" + str(os.getpid())
        # The remote test identity never leaves its host.
        remote = sp.check_output(ssh + ["mktemp -d"], timeout=12, text=True).strip()
        assert re.fullmatch(r"/[a-zA-Z0-9/._-]+/tmp\.[a-zA-Z0-9]+", remote)
        stack.callback(
            sp.run, ssh + ["rm -rf -- " + shlex.quote(remote)], timeout=10, check=False
        )

        def command(server, *args):
            if server == reverse:
                return [exe, *args]
            return ssh + [
                f"cd {shlex.quote(directory)} && export RETERN_HOME={shlex.quote(remote)} && exec "
                + shlex.join([exe, *args])
            ]

        def call(server, *args):
            return sp.check_output(
                command(server, *args), env=env, text=True, timeout=15
            ).strip()

        def launch(server, *args):
            p = sp.Popen(
                command(server, *args),
                env=env,
                stdin=sp.PIPE,
                stdout=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, p)
            return p

        def cleanup(label=name):
            sp.run(
                command(True, "stop", label),
                env=env,
                capture_output=True,
                timeout=10,
                check=False,
            )

        own = call(False, "identity")
        peer = call(True, "identity")
        assert own != peer
        program = ["python3", "-u", "-c", PROGRAM]
        if app:
            cmd = "nvim -u NONE -i NONE -n" if app == "nvim" else drafts.COMMANDS[app]
            setup = drafts.SETUP.replace(
                "work=$(mktemp -d)", 'work=$(mktemp -d "$RETERN_HOME/test.XXXXXXXX")'
            )
            program = ["/bin/sh", "-c", setup + cmd]
        call(True, "new", name, "-d", "--", *program)
        stack.callback(cleanup)
        _, addr, pin = call(True, "share", name, ip + ":0").split()
        assert pin == peer
        call(True, "grant", name, own, "control")
        if bench:
            return measure(call, launch, stack, addr, peer, name, old)
        path = None
        if mux:
            other = name + "-b"
            call(True, "new", other, "-d", "--", *program)
            stack.callback(cleanup, other)
            assert call(True, "share", other, addr).split()[1:] == [addr, pin]
            call(True, "grant", other, own, "control")
        if not reverse and not app:
            address, port = addr.rsplit(":", 1)
            path = PathSwitch((address, int(port)))
            stack.callback(path.close)
            addr = "127.0.0.1:" + str(path.down.getsockname()[1])
        call(False, "peer", "add", "desk", addr, peer)
        target = "desk:" + name
        if mux:
            return multiplex(call, launch, name, other, path)
        if app:
            return application(app, launch, name, target)
        writer = launch(True, "attach", name, "--watch")
        label = re.search(rb"READY-\d+:", frame(writer, b"READY-"))[0]
        observer = launch(False, "attach", target, "--readonly", "--watch")
        frame(observer, label)
        observer.stdin.write(b"X")
        writer.stdin.write(b"A")
        frame(observer, label + b"A")
        stop(observer)
        time.sleep(0.3)
        # Each proxy has one client. Reuse the mapping only after previous viewer exits.
        guest = launch(False, "takeover", target, "--watch")
        frame(guest, label + b"A")
        writer.stdin.write(b"X")
        guest.stdin.write(b"B")
        frame(writer, label + b"AB")
        frame(guest, label + b"AB")
        result = {"server": "linux" if reverse else "mac", "same_pty": True}
        expected = label + (b"AB" if reverse else b"ABPU")
        if not reverse:
            # P is accepted but its acknowledgement is lost. U never reaches
            # the host. Only the latter may be replayed after reconnect.
            path.down_only = True
            guest.stdin.write(b"P")
            frame(writer, label + b"ABP")
            path.mute = True
            guest.stdin.write(b"U")
            time.sleep(12)
            path.mute = path.down_only = False
            start = time.monotonic()
            frame(guest, label + b"ABPU", 20)
            result["exact_replay"] = True
            result["reconnect_ms"] = round(1000 * (time.monotonic() - start), 1)
            guest.stdin.write(b"C")
            frame(writer, expected + b"C")
            frame(guest, expected + b"C")
            path.mute = True
            guest.stdin.write(b"Z")  # discarded when local takes over
            time.sleep(10)
        else:
            guest.stdin.write(b"C")
            frame(writer, expected + b"C")
        local = launch(True, "takeover", name, "--watch")
        frame(local, expected + b"C")
        local.stdin.write(b"D")
        frame(writer, expected + b"CD")
        if not reverse:
            path.mute = False
        frame(guest, expected + b"CD", 35)
        guest.stdin.write(b"X")
        time.sleep(0.2)
        local.stdin.write(b"E")
        for p in (guest, writer, local):
            frame(p, expected + b"CDE")
        call(True, "revoke", name, own)
        assert guest.wait(timeout=10) != 0
        local.stdin.write(b"F")
        frame(writer, expected + b"CDEF")
        local.stdin.write(b"q")
        assert writer.wait(timeout=7) == local.wait(timeout=7) == 0
        result.update(
            handback=True, revoked=True, ordered=True, cut_count=0 if reverse else 2
        )
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    if "--cost" in sys.argv:
        for old in (True, False, False, True, True, False):
            run(*sys.argv[1:4], reverse=False, bench=True, old=old)
    elif "--apps" in sys.argv:
        for app in ("nvim", "codex", "claude"):
            run(*sys.argv[1:4], reverse=False, app=app)
    else:
        run(*sys.argv[1:4], reverse="--reverse" in sys.argv, mux="--mux" in sys.argv)
