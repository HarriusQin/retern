"""Summarize protocol counters. IP figures model minimal headers, not captured wire bytes."""

import argparse
import json
import statistics as stats
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("directory", type=Path, nargs="?", default=Path("results/v3"))
a = parser.parse_args()


def read(name):
    return [json.loads(line) for line in (a.directory / name).read_text().splitlines()]


def observations(filename):
    data = read(filename)
    if filename == "steady.jsonl" and (a.directory / "scroll.jsonl").exists():
        data += read("scroll.jsonl")
    if (a.directory / "release" / filename).is_file():
        data = [o for o in data if o["via"] != "relay"] + read("release/" + filename)
    return data


def metrics(group):
    ms = sorted(t for o in group for t in o["ms"])
    n = len(ms)
    packets = (
        sum(o["steady"]["packets_up"] + o["steady"]["packets_down"] for o in group) / n
    )
    payload = sum(o["steady"]["tx"] + o["steady"]["rx"] for o in group) / n
    header = 40 if group[0]["via"] == "ssh" else 28
    cold = stats.mean(o["up"] + o["down"] for o in group)
    ready = stats.median(o["ready_ms"] for o in group)
    return (
        f"{n:3} {stats.median(ms):6.2f} {ms[(95 * n - 1) // 100]:6.2f} {max(ms):6.2f} "
        f"{packets:4.2f} {payload:7.1f} {payload + header * packets:7.1f} {cold:7.0f} {ready:7.1f} "
        f"{stats.mean(o.get('state_bytes', 0) for o in group):7.0f} {sum(o.get('repairs', 0) for o in group)}"
    )


for file in ("steady.jsonl", "gaps.jsonl"):
    obs = observations(file)
    print(file)
    print(
        "load      mode        n  P50ms  P95ms  maxms  pkt   bytes  IP est  cold B readyms state B repairs"
    )
    key = "app" if file.startswith("steady") else "gap_ms"
    for item in sorted({o[key] for o in obs}):
        for via in ["ssh", "relay-v2", "relay"]:
            group = [o for o in obs if o[key] == item and o["via"] == via]
            if group:
                print(f"{item!s:9} {via:9} {metrics(group)}")
