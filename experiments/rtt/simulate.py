"""Read matched Quinn path results or extract them from the test log."""

import csv
import re
import sys
from collections import defaultdict
from pathlib import Path
from statistics import mean, median

source = Path(__file__).with_name("paths.csv")
columns = [
    "seed",
    "mode",
    "reference_us",
    "srtt_us",
    "pto_us",
    "requests",
    "rejects",
    "lost",
]
if len(sys.argv) > 1:
    text = Path(sys.argv[1]).read_text()
    records = re.findall(r"MATCHED,(\d+,\w+(?:,\d+){6})", text)
    assert len(records) == 128
    source = Path(sys.argv[2]) if len(sys.argv) > 2 else source
    source.write_text(",".join(columns) + "\n" + "\n".join(records) + "\n")
paths = defaultdict(dict)
with source.open() as f:
    for entry in csv.DictReader(f):
        seed, mode = int(entry["seed"]), entry["mode"]
        assert mode not in paths[seed]
        values = {k: int(entry[k]) for k in columns[2:]}
        state = seed
        truth = 74000
        for _ in range(32):
            state = (state * 1664525 + 1013904223) & 0xFFFFFFFF
            truth = (7 * truth + 2000 * (25 + (state >> 8) % 21)) // 8
        assert values["reference_us"] == truth
        paths[seed][mode] = values
assert set(paths) == set(range(1, 33))
modes = ["Off", "Warm", "Feedback", "Retry"]
assert all(set(group) == set(modes) for group in paths.values())
print(
    "policy  median_absolute_error_ms  mean_absolute_error_ms  median_PTO_ms  mean_requests  lower_error_vs_off  lost"
)
for mode in modes:
    rows = [group[mode] for group in paths.values()]
    errors = [abs(r["srtt_us"] - r["reference_us"]) / 1000 for r in rows]
    wins = sum(
        abs(g[mode]["srtt_us"] - g[mode]["reference_us"])
        < abs(g["Off"]["srtt_us"] - g["Off"]["reference_us"])
        for g in paths.values()
    )
    print(
        mode,
        round(median(errors), 2),
        round(mean(errors), 2),
        round(median(r["pto_us"] for r in rows) / 1000, 2),
        round(mean(r["requests"] for r in rows), 2),
        wins,
        sum(r["lost"] for r in rows),
    )
