"""Verify the saved comparison and summarize by workload and policy."""

import json
import sys
from collections import defaultdict
from pathlib import Path
from statistics import median

source = (
    Path(sys.argv[1])
    if len(sys.argv) > 1
    else Path(__file__).with_name("measurements.jsonl")
)
if source.is_dir():
    rows = [
        {"case": f.stem, **json.loads(f.read_text())}
        for f in sorted(source.glob("*.json"))
    ]
else:
    rows = [json.loads(line) for line in source.read_text().splitlines()]
assert rows and len(rows) == len({r["case"] for r in rows})
groups = defaultdict(list)
for row in rows:
    name, mode = row["case"].split("-")
    group = name.rstrip("0123456789")
    s = row["steady"]
    n = 64 if group == "long" else 24 if group == "mixed" else 16
    assert len(row["ms"]) == n
    assert row["app"] == (group if group in ("nvim", "codex", "claude") else "echo")
    assert abs(median(row["ms"]) - row["median"]) < 0.006
    assert row["period_ms"] == (80 if group == "fast" else 160)
    if mode != "ssh":
        assert row["via"] == "relay-session" and row["ack_policy"] == mode
        up = [v for v in row["lengths"] if v > 0]
        down = [-v for v in row["lengths"] if v < 0]
        assert (sum(up), len(up)) == (s["tx"], s["packets_up"])
        assert (sum(down), len(down)) == (s["rx"], s["packets_down"])
        assert len(row["dropped"]) == int(group == "loss")
        if group == "loss":
            assert row["drop_at"] == 9 and row["dropped"][0] >= 30
            assert 0 <= row["drop_delay_ms"] <= row["ms"][8] + 0.01
    else:
        assert row["via"] == "ssh"
    groups[group, mode].append(row)
print("workload mode runs payload_B packets median_ms dropped_key_ms payloads_B")
for (group, mode), trials in sorted(groups.items()):
    payloads = [t["steady"]["tx"] + t["steady"]["rx"] for t in trials]
    packets = [t["steady"]["packets_up"] + t["steady"]["packets_down"] for t in trials]
    print(
        group,
        mode,
        len(trials),
        median(payloads),
        median(packets),
        round(median(t["median"] for t in trials), 3),
        median(t["ms"][8] for t in trials) if group == "loss" else "-",
        ",".join(map(str, payloads)),
    )
if source.is_dir() and len(sys.argv) == 3:
    Path(sys.argv[2]).write_text("".join(json.dumps(r) + "\n" for r in rows))
