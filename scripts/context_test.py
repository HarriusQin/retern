"""Exercise v6/v7 context rejection against an unmodified remote release build."""

import argparse
import json
import os
import re
import select
import shlex
import subprocess as sp
import time

PROGRAM = r"""
import sys,tty,time
tty.setraw(0)
print('READY\r',end='',flush=True)
for i in range(6):
    data=sys.stdin.buffer.read(16)
    assert len(data)==16
    if i==2: data=b'*'*16
    if i==3: time.sleep(.42)
    sys.stdout.buffer.write(b'\r'+data)
    sys.stdout.buffer.flush()
assert sys.stdin.buffer.read(1)==b'q'
"""


def test_executable():
    rows = sp.check_output(
        [
            "cargo",
            "test",
            "--release",
            "--locked",
            "--bin",
            "retern",
            "--no-run",
            "--message-format=json",
        ],
        text=True,
    )
    return next(
        x["executable"]
        for x in map(json.loads, rows.splitlines())
        if x.get("executable") and x.get("profile", {}).get("test")
    )


def check(exe, host, ip, directory, fault, version):
    count = 16 if version == 7 else 6
    cmd = shlex.join(
        [
            directory + "/target/release/retern",
            f"host{version}",
            ip + ":0",
            "--",
            "python3",
            "-c",
            PROGRAM.replace("range(6)", f"range({count})"),
        ]
    )
    server = sp.Popen(
        [
            "ssh",
            "-Tn",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            host,
            cmd,
        ],
        stdout=sp.PIPE,
    )
    client = None
    try:
        ticket = server.stdout.readline()
        assert ticket.startswith(f"TERN{version} ".encode())
        client = sp.Popen(
            [exe, "--ignored", "--exact", "client::context_probe", "--nocapture"],
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            bufsize=0,
            env={**os.environ, "TERN_CONTEXT_FAULT": fault},
        )
        client.stdin.write(ticket)
        frames = []
        blocks = {}
        injected = []

        def wait(expected):
            end = time.monotonic() + 8
            while time.monotonic() < end:
                if not select.select([client.stdout], [], [], 0.3)[0]:
                    continue
                line = client.stdout.readline()
                if not line:
                    break
                probe = re.search(rb"(BLOCK|FAULT) (\d+) (\d+)", line)
                if probe:
                    if probe[1] == b"BLOCK":
                        blocks[int(probe[2])] = int(probe[3])
                    else:
                        injected.append((int(probe[2]), int(probe[3])))
                frame = re.search(rb"FRAME (\d+) ([0-9a-f]*)", line)
                if not frame:
                    continue
                screen = bytes.fromhex(frame[2].decode()).strip()
                if not screen:
                    continue
                if screen != expected:
                    raise AssertionError("unexpected screen was published")
                frames.append(int(frame[1]))
                return
            raise AssertionError("missing screen")

        wait(b"READY")
        time.sleep(0.2)
        delays = []
        for i in range(count):
            ch = 65 + i
            if i == 4:
                time.sleep(2.25)
            # Different characters avoid any fill-only shortcut.
            payload = bytes(ch + k for k in range(16))
            start = time.monotonic()
            if i == 5:
                client.stdin.write(payload[:8])
                time.sleep(0.07)
                client.stdin.write(payload[8:])
            else:
                client.stdin.write(payload)
            wait(b"*" * 16 if i == 2 else payload)
            delays.append(round(1000 * (time.monotonic() - start), 2))
            time.sleep(0.08)
        client.stdin.write(b"q")
        assert client.wait(timeout=10) == 0
        result = server.communicate(timeout=8)[0]
        assert server.returncode == 0 and b"final=ok" in result
        fields = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", result.decode())}
        assert fields["context_resets"] == 1 and fields["repairs"] >= 1, fields
        assert (
            fields["shared_hits"] >= 2
            and fields["input_expired"] > 0
            and fields["cache_expired"] > 0
        )
        assert (
            fields["verified"] == fields["frames"] and fields["input"] == count * 16 + 1
        )
        assert len(set(frames)) == len(frames) == count + 1
        assert len(injected) == 1
        failed, width = injected[0]
        assert width == (2 if fault == "warm" else 4)
        if version == 7:
            after = [v for k, v in blocks.items() if k > failed]
            assert after[0] == 4 and after[-1] == 2, blocks
            assert fields["max_weak"] <= 31
        print(
            json.dumps(
                {
                    "version": version,
                    "fault": fault,
                    "fault_target": failed,
                    "fault_width": width,
                    "block_guards": blocks,
                    "frames": frames,
                    "ms": delays,
                    "verified": True,
                    **{
                        k: fields[k]
                        for k in (
                            "context_resets",
                            "shared_hits",
                            "guard_bytes",
                            "checkpoint_bytes",
                            "repairs",
                            "input_expired",
                            "cache_expired",
                        )
                    },
                }
            ),
            flush=True,
        )
    finally:
        for child in (client, server):
            if child and child.poll() is None:
                child.terminate()
                child.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("host")
    parser.add_argument("ip")
    parser.add_argument("directory")
    parser.add_argument("--v7", action="store_true")
    args = parser.parse_args()
    exe = test_executable()
    for fault in ("wrong", "missing", "warm") if args.v7 else ("wrong", "missing"):
        check(exe, args.host, args.ip, args.directory, fault, 7 if args.v7 else 6)
