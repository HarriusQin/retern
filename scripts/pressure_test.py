"""Flood our own local PTY with redraws while a loopback relay drops downlink only."""

import argparse
import json
import re
import select
import socket
import subprocess as sp
import sys
import threading
import time

parser = argparse.ArgumentParser()
parser.add_argument(
    "--hold",
    action="store_true",
    help="start synchronized output while the screen window is full",
)
args = parser.parse_args()
exe = "target/release/retern"
program = r"""
import os,sys,tty,time
tty.setraw(0)
os.write(1,b'READY')
assert os.read(0,1)==b'x'
for k in range(5000):
    os.write(1, f'\rCOUNT {k:04d}'.encode())
    time.sleep(0.0001)
for _ in range(63):
    assert os.read(0,1)==b'x'
if sys.argv[1]=='hold':
    os.write(1,b'\x1b[?2026h\rDONE 5000')
    assert os.read(0,1)==b'q'
else:
    os.write(1,b'\rDONE 5000')
"""
server = sp.Popen(
    [
        exe,
        "host4",
        "127.0.0.1:0",
        "--",
        sys.executable,
        "-u",
        "-c",
        program,
        "hold" if args.hold else "normal",
    ],
    stdout=sp.PIPE,
)
client = None
stop = threading.Event()
mute = threading.Event()
dropped = 0


def forward():
    global dropped
    peer = None
    while not stop.is_set():
        for sock in select.select([front, back], [], [], 0.02)[0]:
            try:
                packet, src = sock.recvfrom(65535)
            except ConnectionRefusedError:
                return
            if sock is front:
                if peer is None:
                    peer = src
                if peer == src:
                    back.send(packet)
            elif mute.is_set():
                dropped += 1
            elif peer:
                front.sendto(packet, peer)


def wait_for(marker):
    end = time.monotonic() + 10
    while time.monotonic() < end:
        if not select.select([client.stdout], [], [], 0.2)[0]:
            continue
        line = client.stdout.readline()
        if not line:
            break
        if line.startswith(b"FRAME ") and marker in bytes.fromhex(
            line.split(b" ", 2)[2].decode()
        ):
            return
    raise RuntimeError("missing display state", marker)


with (
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as front,
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as back,
):
    t = threading.Thread(target=forward)
    try:
        front.bind(("127.0.0.1", 0))
        ticket = server.stdout.readline().split()
        assert ticket[0] == b"TERN4" and ticket[1].startswith(b"127.0.0.1:")
        back.connect(("127.0.0.1", int(ticket[1].split(b":")[1])))
        ticket[1] = f"127.0.0.1:{front.getsockname()[1]}".encode()
        t.start()
        client = sp.Popen([exe, "probe"], stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
        client.stdin.write(b" ".join(ticket) + b"\n")
        wait_for(b"READY")
        time.sleep(0.25)
        mute.set()
        for _ in range(64):
            client.stdin.write(b"x")
            time.sleep(0.01)
        if args.hold:
            time.sleep(2)
        mute.clear()
        resume_ms = None
        if args.hold:
            wait_for(b"COUNT")
            resumed = time.monotonic()
        wait_for(b"DONE 5000")
        if args.hold:
            resume_ms = round((time.monotonic() - resumed) * 1000, 2)
            client.stdin.write(b"q")
            assert resume_ms < 750, (
                f"hold timeout restarted after recovery: {resume_ms} ms"
            )
        assert client.wait(timeout=8) == server.wait(timeout=8) == 0
        summary = server.stdout.read().decode()
        keys = 65 if args.hold else 64
        assert dropped > 0 and "final=ok" in summary and f"input={keys} " in summary
        peak = int(re.search(r"peak_pending=(\d+)", summary)[1])
        assert peak == 32
        print(
            json.dumps(
                {
                    "updates": 5000,
                    "inputs": keys,
                    "resume_to_held_ms": resume_ms,
                    "downlink_drops": dropped,
                    "verified": True,
                    "summary": summary.strip(),
                }
            )
        )
    finally:
        stop.set()
        if t.is_alive():
            t.join(timeout=2)
        for p in [client, server]:
            if p and p.poll() is None:
                p.terminate()
                p.wait(timeout=5)
