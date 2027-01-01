"""Check interactive pacing and mixed v4 builds on the local loopback only."""

import argparse
import json
import select
import subprocess as sp
import sys
import time

parser = argparse.ArgumentParser()
parser.add_argument("--server", default="target/release/retern")
parser.add_argument("--client", default="target/release/retern")
args = parser.parse_args()
program = r"""
import os,sys,tty,time
tty.setraw(0)
def phase(key,data):
    assert os.read(0,1)==key
    os.write(1,data)
os.write(1,b'READY')
phase(b'a', b'\x1b[H\x1b[2KONE')
phase(b'b', b'\x1b[?2026h\x1b[H\x1b[2KINCOMPLETE')
time.sleep(.08)
os.write(1,b'\x1b[H\x1b[2KSYNC\x1b[?2026l')
# A full-sized read with no short tail must still be displayed.
phase(b'c',b'\x1b[H\x1b[2KFULL'.ljust(1024))
phase(b'd',b'\x1b[?2026h\x1b[H\x1b[2KTIMEOUT')
# Missing end marker. The server has a watchdog, keep the PTY alive.
phase(b'e',b'\x1b[H\x1b[2KEOF')
"""
server = sp.Popen(
    [args.server, "host4", "127.0.0.1:0", "--", sys.executable, "-u", "-c", program],
    stdout=sp.PIPE,
)
client = None
try:
    ticket = server.stdout.readline()
    assert ticket.startswith(b"TERN4 ")
    client = sp.Popen([args.client, "probe"], stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
    client.stdin.write(ticket)
    seen = []
    for key, marker in [
        (b"", b"READY"),
        (b"a", b"ONE"),
        (b"b", b"SYNC"),
        (b"c", b"FULL"),
        (b"d", b"TIMEOUT"),
        (b"e", b"EOF"),
    ]:
        if key:
            client.stdin.write(key)
        limit = time.monotonic() + 5
        while time.monotonic() < limit:
            if not select.select([client.stdout], [], [], 0.2)[0]:
                continue
            line = client.stdout.readline()
            assert line.startswith(b"FRAME "), "missing frame"
            grid = bytes.fromhex(line.split(b" ", 2)[2].decode())
            assert b"INCOMPLETE" not in grid, "synchronized output published early"
            if marker in grid:
                seen.append(marker.decode())
                break
        else:
            raise TimeoutError(marker)
    assert client.wait(timeout=6) == 0
    assert server.wait(timeout=6) == 0 and b"final=ok" in server.stdout.read()
    print(
        json.dumps(
            {
                "server": args.server,
                "client": args.client,
                "observed": seen,
                "verified": True,
            }
        )
    )
finally:
    for p in (client, server):
        if p and p.poll() is None:
            p.terminate()
            p.wait(timeout=4)
