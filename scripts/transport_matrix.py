"""Run SSH, v2 and v3 with the same local steady-state observation window."""

import argparse
import json
import subprocess as sp
import sys
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("host")
parser.add_argument("ip")
parser.add_argument("directory")
parser.add_argument("output", type=Path)
parser.add_argument(
    "--v3-only", action="store_true", help="only remeasure the candidate after tuning"
)
args = parser.parse_args()
args.output.mkdir(parents=True, exist_ok=False)
bench = [
    sys.executable,
    "scripts/bench.py",
    args.host,
    args.ip,
    args.directory,
    "--counters",
]


def record(app, via, gap, log):
    if args.v3_only and via != "relay":
        return
    print(app, via, gap, flush=True)
    result = sp.check_output(
        [*bench, "--app", app, "--via", via, "--gap-ms", str(gap), "--samples", "32"],
        timeout=45,
        text=True,
    )
    assert len(json.loads(result)["ms"]) == 32
    print(result.strip(), file=log, flush=True)


with (args.output / "steady.jsonl").open("x") as log:
    modes = ["ssh", "relay-v2", "relay"]
    for i in range(3):
        for app in ["echo", "redraw", "scroll", "nvim", "codex", "claude"]:
            for via in modes[i:] + modes[:i]:
                record(app, via, 25, log)

with (args.output / "gaps.jsonl").open("x") as log:
    for gap in [0, 10, 34, 50, 100, 300]:
        for via in ["relay", "relay-v2", "ssh"]:
            record("echo", via, gap, log)
