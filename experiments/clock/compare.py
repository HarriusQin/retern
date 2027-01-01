"""Run the same native, final-verified key sequence with three ACK policies."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path


def series():
    for case in ("steady", "loss", "alternating"):
        modes = ["base", "timing", "cost"] if case == "loss" else ["base", "cost"]
        for i in range(3 if case != "alternating" else 2):
            k = i % len(modes)
            for mode in modes[k:] + modes[:k]:
                yield case, i + 1, mode


def main():
    p = argparse.ArgumentParser()
    for name in ("lab", "host", "ip", "remote"):
        p.add_argument(name)
    p.add_argument("--skip", type=int, default=0)
    a = p.parse_args()
    for i, (case, rep, mode) in enumerate(series()):
        if i < a.skip:
            continue
        label = f"{case}.{rep}.{mode}"
        print(label, file=sys.stderr, flush=True)
        env = dict(
            os.environ, TERN_SESSION_V4="1", TERN_ACK_POLICY=mode, TERN_SESSION_V1="0"
        )
        env.pop("TERN_INTERVALS", None)
        if case == "alternating":
            env["TERN_INTERVALS"] = "118,165"
        cmd = [
            sys.executable,
            str(Path(a.lab) / "scripts/bench.py"),
            a.host,
            a.ip,
            a.remote,
            "--via",
            "relay-session",
            "--exe",
            "target/release/tern-clock-lab",
            "--app",
            "echo",
            "--samples",
            "16",
            "--period-ms",
            "160",
        ]
        if case == "loss":
            cmd += ["--drop-at", "9", "--drop-min-bytes", "30"]
        row = json.loads(subprocess.check_output(cmd, env=env, timeout=60))
        if (
            len(row["ms"]) != 16
            or row["temporal_v4"] != 1
            or row["ack_clock"] != ["base", "timing", "cost"].index(mode)
            or len(row["dropped"]) != int(case == "loss")
        ):
            raise ValueError(f"invalid sample {label}")
        print(json.dumps(dict(case=label, **row)), flush=True)


if __name__ == "__main__":
    main()
