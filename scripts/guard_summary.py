"""Validate paired v6/v7/SSH runs and report the cost of the actual guards."""

import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

from guard_matrix import cases
from shared_summary import summarize_group


def validate(row):
    mode = row["via"]
    if (
        len(row["ms"]) != 32
        or row.get("context_resets")
        or row.get("frames") != row.get("verified")
    ):
        raise ValueError("incomplete baseline or unexpected recovery")
    if mode == "ssh":
        return
    if row["verified"] < 32:
        raise ValueError("missing interactive updates")
    if mode == "relay-v7" and (
        sum(row[f"check{i}"] for i in (0, 1, 2, 4)) != row["frames"] + row["repairs"]
        or row["check1"] + 2 * row["check2"] != row["guard_bytes"]
        or 5 * row["check4"] - row["snapshots"] != row["checkpoint_bytes"]
        or row["max_weak"] >= 32
    ):
        raise ValueError("guard budget or width accounting failed")


def read(folder):
    expected = set(cases())
    groups = defaultdict(list)
    for row in map(json.loads, (folder / "paired.jsonl").read_text().splitlines()):
        expected.remove((row["round"], row["app"], row["via"]))
        validate(row)
        groups[row["app"] + "/" + row["via"]].append(row)
    if expected:
        raise ValueError(f"missing samples {expected}")
    out = {}
    for name, rows in groups.items():
        group = summarize_group(rows)
        group["max_ms"] = max(max(row["ms"]) for row in rows)
        if "repairs" in rows[0]:
            group["total_repairs"] = sum(row["repairs"] for row in rows)
        if "guard_bytes" in group:
            group["check_bytes"] = group["guard_bytes"] + group["checkpoint_bytes"]
        if "fixed_cost" in rows[0]:
            for field in (
                "check0",
                "check1",
                "check2",
                "check4",
                "fixed_cost",
                "ack_gaps",
            ):
                group[field] = statistics.mean(x[field] for x in rows)
            group["max_weak"] = max(x["max_weak"] for x in rows)
            group["same_frames_saved"] = group["fixed_cost"] - group["check_bytes"]
        out[name] = group
    return out


if __name__ == "__main__":
    folder = Path(sys.argv[1] if len(sys.argv) > 1 else "results/guards")
    print(json.dumps(read(folder), indent=2, ensure_ascii=False))
