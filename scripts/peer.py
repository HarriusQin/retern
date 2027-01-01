"""Comparison harness. Only UDP lengths and counts leave the forwarder."""

import errno
import os
import pty
import re
import select
import shlex
import socket
import subprocess as sp
import sys
import termios
import threading
import time
from pathlib import Path

from cost import ZERO


class Meter:
    """One local client and a connected UDP socket to the benchmark host."""

    def __init__(self, ip, port):
        self.down = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.down.bind(("127.0.0.1", 0))
        self.local = self.down.getsockname()
        self.up = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.up.connect((ip, port))
        self.counter = ZERO.copy()
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.forward, daemon=True)
        self.drop = False
        self.dropped = []
        self.wait_upload = False
        self.drop_time = None
        self.min_return = 0
        self.trigger_bytes = None
        self.failure = None

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join(timeout=2)
        self.down.close()
        self.up.close()

    def arm(self, min_return=0):
        with self.lock:
            self.drop_time = None
            self.min_return = min_return
            self.wait_upload = True

    def finish_key(self):
        # Never carry a failed length filter into the next keystroke.
        with self.lock:
            self.wait_upload = False
            self.drop = False
            if self.drop_time is None:
                raise RuntimeError("no matching UDP drop during target key")
            return self.drop_time

    def snapshot(self):
        with self.lock:
            if self.failure:
                raise RuntimeError("UDP forwarding failed") from self.failure
            return self.counter.copy()

    def forward(self):
        addr = None
        try:
            while not self.stop.is_set():
                for s in select.select([self.down, self.up], [], [], 0.05)[0]:
                    data, source = s.recvfrom(65535)
                    upload = s is self.down
                    if upload:
                        if addr is not None and source != addr:
                            continue
                        addr = source
                    elif addr is None:
                        continue
                    with self.lock:
                        self.counter["tx" if upload else "rx"] += len(data)
                        self.counter["packets_up" if upload else "packets_down"] += 1
                        if self.wait_upload and upload:
                            self.wait_upload = False
                            self.trigger_bytes = len(data)
                            self.drop = True
                        if self.drop and not upload and len(data) >= self.min_return:
                            self.drop_time = time.monotonic()
                            self.dropped.append(len(data))
                            self.drop = False
                            continue
                    if upload:
                        self.up.send(data)
                    else:
                        self.down.sendto(data, addr)
        except OSError as error:
            self.failure = error


def parse_mosh(data):
    m = re.search(rb"(?m)^MOSH CONNECT ([0-9]{1,5}) ([A-Za-z0-9+/]{22})\r?$", data)
    if not m or not 0 < int(m[1]) < 65536:
        raise ValueError("invalid Mosh bootstrap")
    return int(m[1]), m[2].decode("ascii")


def mosh_command(args, setup, program):
    # mosh-server detaches. Create and remove the temporary working directory
    # inside the remote child, so that its lifetime matches the application.
    child = setup + "\nexport TERM=xterm-256color COLORTERM=truecolor\n" + program
    return "export LANG=en_US.UTF-8 MOSH_SERVER_NETWORK_TMOUT=25; " + shlex.join(
        [
            args.mosh_server,
            "new",
            "-i",
            args.ip,
            "-p",
            "0",
            "-c",
            "256",
            "-l",
            "LANG=en_US.UTF-8",
            "--",
            "/bin/sh",
            "-c",
            child,
        ]
    )


def mosh_client(args, meter, key):
    env = {
        **os.environ,
        "TERM": "xterm-256color",
        "LC_ALL": "C.UTF-8",
        "MOSH_KEY": key,
        "MOSH_PREDICTION_DISPLAY": args.prediction,
        "MOSH_TITLE_NOPREFIX": "1",
    }
    return pty_client([args.mosh_client, meter.local[0], str(meter.local[1])], env)


def et_command(args, setup, program):
    script = Path(__file__).with_name("et_host.py").read_text()
    workload = setup + "\nexport TERM=xterm-256color COLORTERM=truecolor\n" + program
    return shlex.join(
        ["python3", "-u", "-c", script, args.ip, args.et_server, workload]
    )


def et_client(args, line, tmp):
    m = re.fullmatch(rb"([0-9]{1,5}) (/tmp/tern-et-[a-z0-9_]+)\n", line)
    if not m or not 0 < int(m[1]) < 65536:
        raise ValueError("invalid ET bootstrap")
    folder = m[2].decode()
    cmd = [
        args.et_client,
        "--port",
        m[1].decode(),
        "--no-persist",
        "--telemetry=false",
        "--close-on-hangup",
        "--logdir",
        tmp,
        "--terminal-path",
        args.et_terminal,
        "--serverfifo",
        folder + "/et.sock",
        "--ssh-option",
        "BatchMode=yes",
        "--ssh-option",
        "StrictHostKeyChecking=yes",
        "-t",
        "--command",
        "/bin/sh " + folder + "/run.sh",
        args.host,
    ]
    return pty_client(
        cmd, {**os.environ, "TERM": "xterm-256color", "LC_ALL": "C.UTF-8"}
    )


def frontend(cmd, stderr):
    # Acquire the controlling PTY after exec of an isolated helper. The parent
    # may already have threads, so preexec_fn is unsafe here.
    return pty_client(
        [
            sys.executable,
            "-c",
            "import fcntl,os,sys,termios; os.setsid(); fcntl.ioctl(0,termios.TIOCSCTTY,0); os.execvp(sys.argv[1],sys.argv[1:])",
            *cmd,
        ],
        {**os.environ, "TERM": "xterm-256color", "TERN_PREDICT_STATS": "1"},
        stderr,
    )


def pty_client(cmd, env, stderr=sp.DEVNULL):
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (24, 96))
        p = sp.Popen(cmd, stdin=slave, stdout=slave, stderr=stderr, env=env)
        p.stdin = os.fdopen(os.dup(master), "wb", buffering=0)
        p.stdout = os.fdopen(os.dup(master), "rb", buffering=0)
        return p
    finally:
        os.close(slave)
        os.close(master)


class PreviewProbe:
    def __init__(self, key):
        self.marker = b"\x1b[4m" + key + b"\x1b[0m"
        self.at = None
        self.tail = b""

    def feed(self, data, at):
        if self.at is not None:
            return
        block = self.tail + data
        if self.marker in block:
            self.at = at
            self.tail = b""
        else:
            self.tail = block[1 - len(self.marker) :]


def pty_relay(p, viewer, stats=None):
    try:
        while True:
            try:
                data = os.read(p.stdout.fileno(), 65536)
            except OSError as ex:
                if ex.errno == errno.EIO:
                    break
                raise
            if not data:
                break
            if stats is not None:
                at = time.monotonic()
                probe = getattr(p, "preview_probe", None)
                if probe is not None:
                    probe.feed(data, at)
                stats["local_bytes"] = stats.get("local_bytes", 0) + len(data)
            try:
                viewer.stdin.write(data)
            except BrokenPipeError:
                # The harness may already be reaping the observer on failure.
                break
    finally:
        viewer.stdin.close()
