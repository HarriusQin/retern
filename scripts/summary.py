"""Aggregate all samples, not the medians of three runs."""

import json
import math
import statistics
import sys
from pathlib import Path

directory = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("results")
runs = [
    json.loads(line) for line in (directory / "after.jsonl").read_text().splitlines()
]
extra = directory / "compressed.jsonl"
if extra.is_file():
    runs.extend(json.loads(line) for line in extra.read_text().splitlines())
for app in ["echo", "redraw", "nvim", "claude", "codex"]:
    for via in ["ssh", "ssh-c", "retern", "tern"]:
        group = [r for r in runs if r["app"] == app and r["via"] == via]
        if not group:
            continue
        vals = sorted(t for r in group for t in r["ms"])
        if via in ("retern", "tern"):
            assert all(r["frames"] == r["verified"] for r in group)

        def avg(key, records=group):
            return statistics.mean(r.get(key, 0) for r in records)

        print(
            app,
            via,
            len(vals),
            f"p50={statistics.median(vals):.2f} p95={vals[math.ceil(0.95 * len(vals)) - 1]:.2f} max={max(vals):.2f} ready={avg('ready_ms'):.0f} pty={avg('pty'):.0f} state={avg('state_bytes'):.0f} quic={avg('udp_tx') + avg('udp_rx'):.0f} ssh={avg('ssh_tx') + avg('ssh_rx'):.0f} total={avg('up') + avg('down'):.0f}",
        )
