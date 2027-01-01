"""Exercise the real local cache and live QUIC source port migration."""

import json
import os
import shlex
import statistics
import subprocess as sp
import sys
import time
from pathlib import Path

exe = "./target/release/retern"
name = "test-" + str(os.getpid())
procs = []


def launch(cmd):
    p = sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
    procs.append(p)
    return p


def ctl(verb):
    line = sp.check_output([exe, verb, name], timeout=3)
    return {
        key: int(value)
        for part in line.decode().split()
        for key, value in [part.split("=")]
    }


def frame(p, expected):
    import select

    end = time.monotonic() + 6
    while (
        time.monotonic() < end
        and select.select([p.stdout], [], [], max(0, end - time.monotonic()))[0]
    ):
        line = p.stdout.readline()
        if not line:
            break
        if expected in bytes.fromhex(line.decode().split()[2]):
            return int(line.split()[1])
    raise AssertionError("missing " + expected.decode())


def main():
    script = "import tty,sys,time;tty.setraw(0);print('READY',end='',flush=True);assert sys.stdin.read(1)=='a';time.sleep(.25);print('CACHED',end='',flush=True);assert sys.stdin.read(1)=='b';print('MOVED',end='',flush=True);assert sys.stdin.read(1)=='c'"
    version = 3
    for candidate in (4, 5, 6, 7):
        if f"--v{candidate}" in sys.argv[1:]:
            if version != 3:
                raise ValueError("choose one protocol")
            version = candidate
            sys.argv.remove(f"--v{candidate}")
    cmd = [
        exe,
        "host" if version == 3 else f"host{version}",
        "127.0.0.1:0",
        "--",
        "python3",
        "-c",
        script,
    ]
    if len(sys.argv) == 4:
        host, ip, directory = sys.argv[1:]
        cmd[0] = str(Path(directory) / exe)
        cmd[2] = ip + ":0"
        cmd = [
            "ssh",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            host,
            shlex.join(cmd),
        ]
    srv = launch(cmd)
    ticket = srv.stdout.readline()
    assert ticket.startswith(f"TERN{version} ".encode())
    agent = launch([exe, "relay", name])
    agent.stdin.write(b"  " + ticket.replace(b" ", b"\t", 1))
    agent.stdin.close()
    assert agent.stdout.readline() == b"LISTENING\n"

    def join():
        return launch([exe, "watch", name])

    v = join()
    n = frame(v, b"READY")
    assert (
        sp.run(
            [exe, "watch", name],
            stdin=sp.DEVNULL,
            stderr=sp.PIPE,
            check=False,
            timeout=3,
        ).returncode
        != 0
    )
    v.communicate(b"a", timeout=3)
    assert v.returncode == 0
    time.sleep(0.65)
    # Do not include late acks from the background update in the rejoin window.
    end = time.monotonic() + 5
    before = ctl("status")
    while time.monotonic() < end:
        time.sleep(0.35)
        current = ctl("status")
        if current["state"] > n and (current["tx"], current["rx"]) == (
            before["tx"],
            before["rx"],
        ):
            before = current
            break
        before = current
    else:
        raise AssertionError("no quiet window before measuring reconnects")
    assert before["state"] > n
    times = []
    for _ in range(32):
        start = time.monotonic_ns()
        v = join()
        assert frame(v, b"READYCACHED") == before["state"]
        times.append(round((time.monotonic_ns() - start) / 1e6, 3))
        v.communicate(timeout=2)
        assert not v.returncode
    after = ctl("status")
    assert after["tx"] == before["tx"] and after["rx"] == before["rx"], (before, after)
    v = join()
    frame(v, b"CACHED")
    moved = ctl("migrate")
    assert moved["port"] != before["port"]
    v.stdin.write(b"b")
    v.stdin.flush()
    frame(v, b"READYCACHEDMOVED")
    v.stdin.write(b"c")
    v.stdin.flush()
    assert v.wait(timeout=5) == agent.wait(timeout=5) == srv.wait(timeout=5) == 0
    assert b"final=ok" in srv.stdout.read()
    assert sp.run([exe, "status", name], stderr=sp.PIPE, check=False).returncode
    print(
        json.dumps(
            {
                "warm_ms": times,
                "median": statistics.median(times),
                "p95": sorted(times)[30],
                "udp_bytes": 0,
                "migration": True,
                "background": True,
            }
        )
    )


try:
    main()
finally:
    for p in reversed(procs):
        if p.poll() is None:
            p.terminate()
            p.wait(timeout=3)
