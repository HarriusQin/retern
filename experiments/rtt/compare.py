"""Run the authorized Linux to Mac experiment, one session at a time."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

from report import metrics

p = argparse.ArgumentParser(description=__doc__)
for arg in ("lab", "host", "ip", "remote", "out"):
    p.add_argument(arg)
p.add_argument("cases", nargs="*", help="e.g. fall1-off live1-feedback loss1-warm")
args = p.parse_args()
out = Path(args.out)
out.mkdir(exist_ok=True, parents=True)
modes = ["off", "warm", "feedback"]
schedule = []
for group, count in [("fall", 3), ("live", 2), ("loss", 3), ("rise", 1), ("fast", 1)]:
    for i in range(count):
        schedule.extend(f"{group}{i + 1}-{mode}" for mode in modes[i:] + modes[:i])
# Separate follow-up with its own interleaved controls.
for i in range(1, 4):
    order = ["retry", "off"] if i % 2 else ["off", "retry"]
    schedule.extend(f"recheck{i}-{m}" for m in order)
schedule.extend(
    [
        "live3-retry",
        "live3-off",
        "loss4-off",
        "loss4-retry",
        "rise2-retry",
        "fast2-retry",
    ]
)
for prefix in ("loss5", "loss6", "live4", "live5"):
    order = ["retry", "off"] if prefix in ("loss5", "live5") else ["off", "retry"]
    schedule.extend(f"{prefix}-{m}" for m in order)
for case in args.cases or schedule:
    name, mode = case.split("-")
    group = name.rstrip("0123456789")
    n, period, step = {
        "fall": (32, 160, -24),
        "recheck": (32, 160, -24),
        "live": (64, 160, 0),
        "loss": (32, 160, -24),
        "rise": (32, 160, 35),
        "fast": (16, 80, 0),
    }[group]
    env = {
        **os.environ,
        "TERN_ACK_POLICY": "adaptive",
        "TERN_RTT_SAMPLE": mode,
        "TERN_RTT_STEP_MS": str(step),
    }
    for key in ("TERN_ECHO_LONG_ACK", "TERN_INTERVALS", "TERN_QUICK_ACK"):
        env.pop(key, None)
    cmd = [
        sys.executable,
        str(Path(args.lab) / "scripts/bench.py"),
        args.host,
        args.ip,
        args.remote,
        "--exe",
        "target/release/tern-rtt-lab",
        "--via",
        "relay-session",
        "--app",
        "echo",
        "--counters",
        "--samples",
        str(n),
        "--period-ms",
        str(period),
    ]
    if group == "loss":
        cmd.extend(["--drop-at", "25", "--drop-min-bytes", "30"])
    dest = out / (case + ".json")
    if dest.exists() and dest.stat().st_size:
        row = json.loads(dest.read_text())
    else:
        for attempt in range(1, 4):
            proc = subprocess.run(
                cmd, env=env, capture_output=True, text=True, check=False, timeout=55
            )
            if proc.returncode == 0:
                row = json.loads(proc.stdout)
                break
            print(case, "failed attempt", attempt, flush=True)
            with (out / (case + ".err")).open("a") as log:
                log.write(proc.stderr)
        else:
            raise RuntimeError(case)
        dest.write_text(proc.stdout)
    assert (
        row["sampling"] == mode and row["period_ms"] == period and len(row["ms"]) == n
    )
    assert row.get("rtt_step_ms", 0) == step and len(row["dropped"]) == int(
        group == "loss"
    )
    print(case, metrics(row), flush=True)
