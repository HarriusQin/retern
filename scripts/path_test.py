"""Observe only lengths and drop whole encrypted UDP payloads on our own test path."""

import argparse
import json
import re
import select
import shlex
import socket
import subprocess as sp
import threading
import time

parser = argparse.ArgumentParser()
parser.add_argument("host")
parser.add_argument("ip")
parser.add_argument("directory")
versions = parser.add_mutually_exclusive_group()
versions.add_argument("--v7", action="store_true", help="adaptive context checks")
versions.add_argument(
    "--v6", action="store_true", help="short-lived input references with context checks"
)
versions.add_argument(
    "--v5", action="store_true", help="exercise alternating templates with packet loss"
)
versions.add_argument("--v4", action="store_true", help="use the conditional codec")
versions.add_argument("--v2", action="store_true")
parser.add_argument(
    "--expect-cid",
    type=int,
    choices=range(1, 21),
    metavar="BYTES",
    help="assert each endpoint's issued connection ID length",
)
a = parser.parse_args()
version = 7 if a.v7 else 6 if a.v6 else 5 if a.v5 else 4 if a.v4 else 2 if a.v2 else 3
exe = "target/release/retern"
script = """import sys,tty
tty.setraw(0)
print('READY',end='',flush=True)
for key in 'abcdefghijklmnop':
    assert sys.stdin.read(1)==key
    print(key,end='',flush=True)
for key in '1234':
    assert sys.stdin.read(1)==key
    print('SEEN'+key,end='',flush=True)
assert sys.stdin.read(1)=='q'"""
if a.v5 or a.v6 or a.v7:
    # Every keystroke, including the lost updates, alternates the same two panels.
    script = r"""import sys,tty
tty.setraw(0)
print('READY',end='',flush=True)
line=''
for j,key in enumerate('abcdefghijklmnop1234'):
    assert sys.stdin.read(1)==key
    line+=key if key.isalpha() else 'SEEN'+key
    payload = "ABCDEFGH"*11 if j%2==0 else "\x1b[2K"
    print("".join(f"\x1b[{i};1H"+payload for i in range(2,24))+"\x1b[1;1H"+line,end="",flush=True)
assert sys.stdin.read(1)=='q'"""
cmd = [
    a.directory + "/" + exe,
    {2: "serve", 3: "host", 4: "host4", 5: "host5", 6: "host6", 7: "host7"}[version],
    a.ip + ":0",
    "--",
    "python3",
    "-c",
    script,
]
server = sp.Popen(
    [
        "ssh",
        "-T",
        "-n",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        a.host,
        shlex.join(cmd),
    ],
    stdout=sp.PIPE,
)
stop = threading.Event()
up = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
local = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
local.bind(("127.0.0.1", 0))
capture = []
initial_lengths = {}
drops = []
blackout = 0
discard = False


def forward():
    global discard
    source = None
    while not stop.is_set():
        for s in select.select([local, up], [], [], 0.05)[0]:
            packet, addr = s.recvfrom(65535)
            if s is local:
                if source is not None and addr != source:
                    continue
                source = addr
            elif source is None:
                continue
            item = ["up" if s is local else "down", len(packet)]
            # Only the two public length fields of each first v1 long header.
            # Do not keep connection IDs, credentials or encrypted data.
            direction = item[0]
            if (
                direction not in initial_lengths
                and len(packet) >= 7
                and packet[0] & 128
                and packet[1:5] == bytes([0, 0, 0, 1])
            ):
                dst = packet[5]
                if dst <= 20 and len(packet) > 6 + dst:
                    initial_lengths[direction] = (dst, packet[6 + dst])
            capture.append(item)
            if time.monotonic() < blackout or (s is up and discard):
                discard = False
                drops.append(item)
                continue
            if s is up:
                local.sendto(packet, source)
            else:
                up.send(packet)


def frame(expected):
    end = time.monotonic() + 8
    while time.monotonic() < end:
        if not select.select([client.stdout], [], [], 0.5)[0]:
            continue
        line = client.stdout.readline()
        if not line:
            break
        if line.startswith(b"FRAME ") and expected in bytes.fromhex(
            line.split()[2].decode()
        ):
            return
    raise AssertionError("missing controlled echo")


def key(ch):
    start = time.monotonic()
    client.stdin.write(ch.encode())
    frame(ch.encode() if ch.isalpha() else b"SEEN" + ch.encode())
    return round(1000 * (time.monotonic() - start), 2)


client = None
thread = threading.Thread(target=forward, daemon=True)
try:
    ticket = server.stdout.readline().split()
    assert len(ticket) == 4 and ticket[0] == f"TERN{version}".encode()
    host, port = ticket[1].decode().rsplit(":", 1)
    assert host == a.ip
    up.connect((host, int(port)))
    ticket[1] = ("127.0.0.1:" + str(local.getsockname()[1])).encode()
    thread.start()
    client = sp.Popen([exe, "probe"], stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
    client.stdin.write(b" ".join(ticket) + b"\n")
    frame(b"READY")
    time.sleep(0.45)
    start = len(capture)
    ms = []
    for ch in "abcdefghijklmnop":
        if (a.v5 or a.v6 or a.v7) and ch == "g":
            # Drop one update after seeding both alternating templates. The
            # following keys must keep decoding after the reliable repair.
            time.sleep(0.42)
            discard = True
        ms.append(key(ch))
        time.sleep(0.025)
    time.sleep(0.42)
    steady = capture[start:]
    # First reverse packet after quiescence is normally the only update.
    tails = []
    for ch in "123":
        discard = True
        tails.append(key(ch))
        time.sleep(0.42)
    blackout = time.monotonic() + 1
    recovery = key("4")
    assert recovery >= 1000 and len(drops) > 3
    client.stdin.write(b"q")
    assert client.wait(timeout=8) == server.wait(timeout=8) == 0
    summary = server.stdout.read().decode()
    assert "final=ok" in summary and "input=21 " in summary
    repairs = int(re.search(r"repairs=(\d+)", summary)[1])
    assert repairs >= 1
    templates = {}
    if a.v5 or a.v6 or a.v7:
        templates = {k: int(v) for k, v in re.findall(r"(template_\w+)=(\d+)", summary)}
        assert templates["template_hits"] > 0 and repairs >= 2
        templates["midstream_drop_ms"] = ms[6]
    assert initial_lengths["up"][0] >= 8
    assert initial_lengths["down"][0] == initial_lengths["up"][1]
    if a.expect_cid is not None:
        assert initial_lengths["up"][1] == initial_lengths["down"][1] == a.expect_cid, (
            initial_lengths
        )
    print(
        json.dumps(
            {
                **templates,
                "v": version,
                "first_dcid_scid_bytes": initial_lengths,
                "ms": ms,
                "payload_lengths": steady,
                "drops": drops,
                "tail_ms": tails,
                "blackout_ms": 1000,
                "recovered_ms": recovery,
                "repairs": repairs,
                "input": 21,
                "verified": True,
            }
        )
    )
finally:
    stop.set()
    if thread.is_alive():
        thread.join(0.3)
    for p in [client, server]:
        if p is not None and p.poll() is None:
            p.terminate()
            p.wait(timeout=4)
    local.close()
    up.close()
