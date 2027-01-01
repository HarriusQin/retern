"""Paired interactive measurements. Both orders, fresh processes, no submitted prompts."""

import argparse
import json
import subprocess
import sys
from pathlib import Path

APPS = ["echo", "nvim", "codex", "claude", "scroll", "redraw", "clear"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("host")
    parser.add_argument("ip")
    parser.add_argument("directory")
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--samples", type=int, default=32, choices=range(1, 65), metavar="1..64"
    )
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    for order, apps in [
        (("relay-v4", "ssh"), APPS),
        (("ssh", "relay-v4"), reversed(APPS)),
    ]:
        for app in apps:
            for via in order:
                path = args.output / ("ssh.jsonl" if via == "ssh" else "after.jsonl")
                cmd = [
                    sys.executable,
                    "scripts/bench.py",
                    args.host,
                    args.ip,
                    args.directory,
                    "--via",
                    via,
                    "--app",
                    app,
                    "--samples",
                    str(args.samples),
                    "--counters",
                ]
                for attempt in range(2):
                    print(app, via, attempt + 1, flush=True)
                    proc = subprocess.run(
                        cmd, check=False, stdout=subprocess.PIPE, text=True
                    )
                    if proc.returncode == 0:
                        row = json.loads(proc.stdout)
                        if len(row["ms"]) != args.samples:
                            raise RuntimeError("partial sample")
                        with path.open("a") as f:
                            f.write(json.dumps(row) + "\n")
                        break
                    with (args.output / "failed.txt").open("a") as f:
                        f.write(
                            f"{app} {via} attempt={attempt + 1} exit={proc.returncode}\n"
                        )
                else:
                    raise RuntimeError(f"could not measure {app} {via}")


if __name__ == "__main__":
    main()
