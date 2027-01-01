"""Validate the ACK traces and report per-run and per-policy metrics."""

import json
import sys
from collections import defaultdict
from pathlib import Path
from statistics import median


def metrics(row):
    t = row["rtt_trace_us"]
    assert 10 < len(t) < 96
    s = row["steady"]
    assert row["app"] == "echo" and row["via"] == "relay-session"
    for sign, b, p in [(1, "tx", "packets_up"), (-1, "rx", "packets_down")]:
        a = [sign * x for x in row["lengths"] if sign * x > 0]
        assert sum(a) == s[b] and len(a) == s[p]
    if row["dropped"]:
        assert len(row["dropped"]) == 1 and row["dropped"][0] >= 30
        assert row["drop_at"] == 25 and row["ms"][24] >= row["drop_delay_ms"]
    rejected = 0
    prev = None
    for raw, report, delay, floor, used, smooth, pto, limit in t:
        assert delay == min(report, limit)
        assert floor <= raw and pto >= smooth
        assert used == raw or abs(used - (raw - delay)) <= 1
        if raw - delay < floor:
            assert used == raw
        elif raw - delay > floor:
            assert abs(used - (raw - delay)) <= 1
        if prev is not None:
            assert abs(smooth - (7 * prev + used) / 8) < 2
        prev = smooth
        rejected += int(used == raw and delay >= 10000)
    tail = t[-9:-1]
    return {
        "bytes": s["tx"] + s["rx"],
        "packets": s["packets_up"] + s["packets_down"],
        "cal": row.get("calibrations", 0),
        "reject": rejected,
        "floor": round(tail[-1][3] / 1000, 2),
        "srtt": round(median(r[5] for r in tail) / 1000, 2),
        "pto": round(median(r[6] for r in tail) / 1000, 2),
        "echo": round(median(row["ms"][-8:]), 2),
        "drop": row["ms"][24] if row["dropped"] else 0,
    }


def main():
    source = (
        Path(sys.argv[1])
        if len(sys.argv) > 1
        else Path(__file__).with_name("measurements.jsonl")
    )
    if source.is_dir():
        rows = [
            {"case": f.stem, **json.loads(f.read_text())}
            for f in sorted(source.glob("*.json"))
            if f.stat().st_size
        ]
    else:
        rows = [json.loads(line) for line in source.read_text().splitlines()]
    assert rows and len(rows) == len({r["case"] for r in rows})
    groups = defaultdict(list)
    for row in rows:
        name, mode = row["case"].split("-")
        assert row["sampling"] == mode
        group = name.rstrip("0123456789")
        if name in (
            "live3",
            "live4",
            "live5",
            "loss4",
            "loss5",
            "loss6",
            "rise2",
            "fast2",
        ):
            group += "-recheck"
        groups[group, mode].append(metrics(row))
    print("group mode n", *metrics(rows[0]))
    for (g, m), trials in sorted(groups.items()):
        print(
            g,
            m,
            len(trials),
            *(round(median(t[k] for t in trials), 3) for k in trials[0]),
        )
    if source.is_dir() and len(sys.argv) == 3:
        Path(sys.argv[2]).write_text("".join(json.dumps(r) + "\n" for r in rows))


if __name__ == "__main__":
    main()
