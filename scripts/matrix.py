"""Collect paired latency observations into a fresh output directory."""

import argparse
import json
import subprocess
import sys
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("host")
parser.add_argument("ip")
parser.add_argument("directory")
parser.add_argument("output", type=Path)
parser.add_argument("--samples", type=int, default=32, choices=range(1, 65))
args = parser.parse_args()
args.output.mkdir(parents=True, exist_ok=False)
apps = ("claude", "codex", "nvim", "echo", "redraw")


def observe(app, transport, stream):
    print(app, transport, flush=True)
    result = subprocess.check_output(
        [
            sys.executable,
            "scripts/bench.py",
            args.host,
            args.ip,
            args.directory,
            "--samples",
            str(args.samples),
            "--via",
            transport,
            "--app",
            app,
        ],
        text=True,
        timeout=45,
    )
    o = json.loads(result)
    if len(o["ms"]) != args.samples:
        raise RuntimeError("incomplete measurements")
    print(result.strip(), file=stream, flush=True)


with (args.output / "after.jsonl").open("x") as log:
    for i in range(3):
        for app in apps:
            for via in ("retern", "ssh") if i == 1 else ("ssh", "retern"):
                observe(app, via, log)
with (args.output / "compressed.jsonl").open("x") as log:
    for _ in range(3):
        for app in ("echo", "redraw", "nvim", "claude", "codex"):
            observe(app, "ssh-c", log)
