#!/usr/bin/env python3
"""Run a serial two-host ACK comparison. Successful cases resume from disk."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

p = argparse.ArgumentParser(description=__doc__)
for arg in ("lab", "host", "ip", "remote", "out"):
    p.add_argument(arg)
p.add_argument("cases", nargs="*", help="e.g. slow1-base fast1-fixed loss1-adaptive")
args = p.parse_args()
out = Path(args.out)
out.mkdir(exist_ok=True, parents=True)
modes = ["adaptive", "base", "fixed"]
schedule = []
for group, times in [
    ("slow", 3),
    ("loss", 3),
    ("fast", 2),
    ("mixed", 1),
    ("jitter", 1),
]:
    for i in range(times):
        order = modes[i:] + modes[:i]
        if group == "loss":
            order.insert((i + 1) % 4, "timing")
        if group == "slow":
            order.append("ssh")
        schedule.extend(f"{group}{i + 1}-{m}" for m in order)
apps = ("nvim", "claude", "codex")
for i, app in enumerate(apps):
    order = ["base", "adaptive", "ssh"]
    schedule.extend(f"{app}1-{m}" for m in order[i:] + order[:i])
schedule.extend(["long1-base", "long1-adaptive", "long1-ssh"])
for case in args.cases or schedule:
    name, mode = case.split("-")
    group = name.rstrip("0123456789")
    n, period = 16, 160
    env = os.environ.copy()
    for key in ("TERN_ECHO_LONG_ACK", "TERN_ACK_POLICY", "TERN_INTERVALS"):
        env.pop(key, None)
    extra = []
    if group == "fast":
        period = 80
    elif group == "long":
        n = 64
    elif group == "mixed":
        n = 24
        env["TERN_INTERVALS"] = ",".join(["80"] * 6 + ["160"] * 12 + ["80"] * 6)
    elif group == "jitter":
        env["TERN_INTERVALS"] = "83,155,115,224,95,170,132,307"
    elif group == "loss":
        extra += ["--drop-at", "9", "--drop-min-bytes", "30"]
    elif group != "slow" and group not in apps:
        raise ValueError(group)
    if mode == "ssh":
        extra += ["--via", "ssh"]
    else:
        env["TERN_ACK_POLICY"] = mode
        extra += ["--via", "relay-session", "--exe", "target/release/tern-ack-lab"]
    cmd = [
        sys.executable,
        str(Path(args.lab) / "scripts/bench.py"),
        args.host,
        args.ip,
        args.remote,
        "--app",
        group if group in apps else "echo",
        "--samples",
        str(n),
        "--period-ms",
        str(period),
        "--counters",
        *extra,
    ]
    path = out / (case + ".json")
    if path.exists() and path.stat().st_size:
        record = json.loads(path.read_text())
    else:
        for attempt in range(1, 4):
            trial = subprocess.run(
                cmd, check=False, env=env, capture_output=True, text=True, timeout=50
            )
            if trial.returncode == 0:
                record = json.loads(trial.stdout)
                break
            print(case, "failed", attempt, "see the local error log", flush=True)
            with (out / (case + ".err")).open("a") as log:
                log.write(trial.stderr)
        else:
            raise RuntimeError(case)
        path.write_text(trial.stdout)
    s = record["steady"]
    assert record["app"] == (group if group in apps else "echo")
    assert record["period_ms"] == period
    assert record["via"] == ("ssh" if mode == "ssh" else "relay-session")
    assert len(record["ms"]) == n
    if mode != "ssh":
        assert record["ack_policy"] == mode
        assert sum(x for x in record["lengths"] if x > 0) == s["tx"]
        assert sum(-x for x in record["lengths"] if x < 0) == s["rx"]
        assert len(record["dropped"]) == int(group == "loss")
    print(
        case,
        s["tx"] + s["rx"],
        s["packets_up"],
        s["packets_down"],
        record["median"],
        record["ms"][8],
        *(
            record.get(k, "-")
            for k in (
                "ack_peak_ms",
                "ack_extended",
                "ack_changes",
                "ack_loss",
                "ack_probes",
                "peer_probes",
                "tail_requeues",
                "min_rtt_ms",
                "srtt_ms",
            )
        ),
        flush=True,
    )
