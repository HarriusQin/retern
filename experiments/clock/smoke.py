"""Local native-session smoke test with delayed UDP and optional one-packet loss."""

import json
import os
import re
import select
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import deque
from contextlib import ExitStack
from pathlib import Path

sys.path.insert(0, str(Path("scripts").resolve()))
import session_test as session


class Delay:
    def __init__(self, server):
        self.server = server
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.local = "127.0.0.1:" + str(self.sock.getsockname()[1])
        self.counts = (0, 0)
        self.upload = False
        self.dropped = 0
        self.armed = False
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.worker, daemon=True)
        self.thread.start()

    def close(self):
        self.stop.set()
        self.thread.join(timeout=1)
        self.sock.close()

    def worker(self):
        queue = deque()
        client = None
        while not self.stop.is_set():
            while queue and time.monotonic() >= queue[0][0]:
                _, datagram, addr = queue.popleft()
                self.sock.sendto(datagram, addr)
            timeout = max(0, queue[0][0] - time.monotonic()) if queue else 0.05
            if select.select([self.sock], [], [], timeout)[0]:
                datagram, src = self.sock.recvfrom(65535)
                total, packets = self.counts
                self.counts = (total + len(datagram), packets + 1)
                if src == self.server:
                    if self.armed and self.upload and len(datagram) >= 30:
                        self.armed = False
                        self.dropped += 1
                        continue
                    dst = client
                else:
                    if client is not None and src != client:
                        continue
                    client, dst = src, self.server
                    self.upload = self.armed
                queue.append((time.monotonic() + 0.027, datagram, dst))


def run(mode, loss):
    session.EXE = "target/release/tern-clock-lab"
    with ExitStack() as stack:
        root = Path(
            stack.enter_context(tempfile.TemporaryDirectory(dir="target"))
        ).resolve()

        def launch(home, *args):
            p = subprocess.Popen(
                [session.EXE, *args],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                bufsize=0,
                env={
                    **os.environ,
                    "RETERN_HOME": str(root / home),
                    "TERN_HOME": str(root / home),
                    "TERN_SESSION_V1": "0",
                    "TERN_SESSION_V3": "1",
                    "TERN_QUICK_ACK": "0",
                    "TERN_SESSION_STATS": "1",
                    "TERN_ACK_POLICY": mode,
                },
            )
            stack.callback(session.stop, p)
            return p

        pin = session.identity(root / "client")
        server = launch(
            "host",
            "serve-session",
            "127.0.0.1:0",
            pin,
            "--ttl",
            "8",
            "--",
            sys.executable,
            "-u",
            str(Path("scripts/echo.py").resolve()),
        )
        ready, addr, peer = session.line(server).decode().split()
        assert ready == "SERVING"
        ip, port = addr.split(":")
        path = Delay((ip, int(port)))
        stack.callback(path.close)
        name = f"clock-{os.getpid()}"
        agent = launch("client", "open", name, path.local, peer)
        assert session.line(agent) == b"LISTENING\n"
        watch = launch("client", "watch", name)
        text = b"READY"
        session.frame(watch, text)
        time.sleep(0.35)
        before, count = path.counts
        elapsed = []
        for i in range(12):
            if i == 8 and loss:
                path.armed = True
            key = bytes([65 + i])
            text += key
            start = time.monotonic()
            watch.stdin.write(key)
            session.frame(watch, text)
            elapsed.append(round(1000 * (time.monotonic() - start), 2))
            time.sleep(max(0, start + 0.16 - time.monotonic()))
        time.sleep(0.35)
        after, packets = path.counts
        watch.stdin.write(b"\x04")
        assert agent.wait(timeout=8) == server.wait(timeout=8) == 0
        report = server.stdout.read().decode()
        assert "final=ok" in report
        summary = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", report)}
        assert path.dropped == int(loss)
        expected_mode = {"base": 0, "timing": 1, "cost": 2}[mode]
        assert summary.get("ack_clock") == expected_mode, "wrong mode"
        print(
            json.dumps(
                dict(
                    mode=mode,
                    dropped=path.dropped,
                    key9=elapsed[8],
                    udp_bytes=after - before,
                    packets=packets - count,
                    median=round(statistics.median(elapsed), 2),
                    **{
                        k: summary[k]
                        for k in [
                            "combined",
                            "ack_changes",
                            "ack_peak_ms",
                            "ack_extended",
                            "ack_loss",
                            "peer_probes",
                            "tail_requeues",
                            "min_rtt_ms",
                            "srtt_ms",
                        ]
                    },
                )
            ),
            flush=True,
        )
        if mode == "base":
            assert summary["ack_extended"] == 0
        elif not loss:
            assert summary["ack_extended"] and summary["ack_peak_ms"] > 40
        if mode != "cost":
            assert summary["tail_requeues"] == 0


if __name__ == "__main__":
    for spec in sys.argv[1:] or ["base", "cost", "timing-loss", "cost-loss"]:
        if spec.removesuffix("-loss") not in ("base", "cost", "timing"):
            raise ValueError(spec)
        run(spec.removesuffix("-loss"), spec.endswith("-loss"))
