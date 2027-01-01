"""Report pooled visible-key timing and per-run byte counts for a paired run."""

import json
import math
import statistics
import sys
from pathlib import Path

from adaptive import APPS


def load(path):
    with path.open() as file:
        return [json.loads(line) for line in file]


def summarize(rows, app):
    rows = [r for r in rows if r["app"] == app]
    if len(rows) != 2:
        raise ValueError(f"{app} needs two rounds")
    keys = sorted(t for r in rows for t in r["ms"])
    return {
        "keys": len(keys),
        "median": round(statistics.median(keys), 2),
        "p95": keys[math.ceil(len(keys) * 0.95) - 1],
        "steady": statistics.mean(r["steady"]["tx"] + r["steady"]["rx"] for r in rows),
        "whole": statistics.mean(r["up"] + r["down"] for r in rows),
        **(
            {
                k: statistics.mean(r[k] for r in rows)
                for k in (
                    "v3_reference",
                    "state_bytes",
                    "encode_p50_us",
                    "encode_p95_us",
                    "blank_maps",
                )
            }
            if "v3_reference" in rows[0]
            else {}
        ),
    }


def main():
    base = Path(sys.argv[1])
    v4 = load(base / "after.jsonl")
    ssh = load(base / "ssh.jsonl")
    for app in APPS:
        a = summarize(v4, app)
        b = summarize(ssh, app)
        if a["keys"] != b["keys"]:
            raise ValueError(f"{app} sample sizes differ")
        print(json.dumps({"app": app, "v4": a, "ssh": b}))


if __name__ == "__main__":
    main()
