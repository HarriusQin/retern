"""Reproducible counter comparison. Mosh predictions are disabled for remote latency."""

import argparse
import contextlib
import json
import os
import signal
import subprocess
import sys
from pathlib import Path

from shared_matrix import APPS


def cases(tcp=False):
    for i in (1, 2):
        for app in APPS:
            modes = ("et", "ssh") if tcp else ("relay-v7", "mosh", "ssh-c")
            for mode in modes if i == 1 else reversed(modes):
                yield i, app, mode


def check_observers(rows):
    if len({r.get("observer", "legacy") for r in rows}) > 1:
        raise ValueError("mixed observer versions")


def validate(row, n):
    mode = row["via"]
    if "pause_every" in row:
        raise ValueError("interrupted workload")
    if "quick_ack" in row:
        raise ValueError("experimental QUIC ACK policy in baseline")
    if "early_repairs" in row:
        raise ValueError("experimental repair policy in baseline")
    if len(row["ms"]) != n or min(row["steady"].values()) < 0:
        raise ValueError("incomplete observation")
    if mode == "relay-v7" and (
        row["frames"] != row["verified"] or row["context_resets"]
    ):
        raise ValueError("incomplete or rejected ReTern state")
    if (
        row.get("display") in ("predict", "fast")
        or "preview" in row
        or (mode == "mosh" and row["prediction"] != "never")
    ):
        raise ValueError("local prediction not comparable")
    if mode in ("mosh", "relay-v7") and not row.get("udp_meter"):
        raise ValueError("UDP counters required")


def run_driver(cmd, timeout=65, grace=3):
    # The SSH launcher, PTY client and observer share a private process group.
    # On failure, ensure the whole group is stopped before the next run.
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, start_new_session=True) as child:
        try:
            data, _ = child.communicate(timeout=timeout)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, cmd)
            return data
        except BaseException:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGTERM)
            try:
                child.communicate(timeout=grace)
            except subprocess.TimeoutExpired:
                pass
            with contextlib.suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGKILL)
            child.communicate()
            raise


def main():
    p = argparse.ArgumentParser()
    p.add_argument("host")
    p.add_argument("ip")
    p.add_argument("directory")
    p.add_argument("--mosh-server", default="mosh-server")
    p.add_argument("--mosh-client", default="mosh-client")
    p.add_argument("--et-client", default="et")
    p.add_argument("--et-server", default="etserver")
    p.add_argument("--et-terminal", default="etterminal")
    group = p.add_mutually_exclusive_group()
    group.add_argument("--loss", action="store_true")
    group.add_argument(
        "--tcp", action="store_true", help="ET and plain SSH control series"
    )
    p.add_argument(
        "--resume", type=Path, help="skip previously written complete records"
    )
    args = p.parse_args()
    done = set()
    if args.resume and args.resume.exists():
        for line in args.resume.read_text().splitlines():
            r = json.loads(line)
            validate(r, 12 if args.loss else 32)
            check_observers([r, {"observer": "buffered"}])
            done.add((r["round"], r["app"], r["via"]))
    tests = (
        cases(args.tcp)
        if not args.loss
        else ((i, "paste", mode) for i in range(1, 4) for mode in ("mosh", "relay-v7"))
    )
    for i, app, mode in tests:
        if (i, app, mode) in done:
            continue
        print(i, app, mode, file=sys.stderr, flush=True)
        cmd = [
            sys.executable,
            str(Path(__file__).with_name("bench.py")),
            args.host,
            args.ip,
            args.directory,
            "--via",
            mode,
            "--app",
            app,
            "--counters",
        ]
        if mode == "et":
            cmd.extend(
                [
                    "--et-client",
                    args.et_client,
                    "--et-server",
                    args.et_server,
                    "--et-terminal",
                    args.et_terminal,
                ]
            )
        if mode == "mosh":
            cmd.extend(
                ["--mosh-server", args.mosh_server, "--mosh-client", args.mosh_client]
            )
        if mode == "relay-v7":
            cmd.append("--meter")
        if args.loss:
            cmd.extend(["--drop-at", "7", "--samples", "12"])
        data = json.loads(run_driver(cmd))
        validate(data, 12 if args.loss else 32)
        print(json.dumps({"round": i, **data}), flush=True)


if __name__ == "__main__":
    main()
