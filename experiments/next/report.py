"""Recheck every run and emit the figures in docs/session4.md, offline."""

import argparse
import itertools
import json
import math
import sys
from collections import defaultdict
from pathlib import Path
from statistics import median

from oracle import summary
from run import cases

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "economics"))
sys.path.insert(0, str(HERE.parent / "clock"))
from compare import series
from model import FIELDS, check, check_lengths, packets, read, require, volume


def aggregate(rows):
    delays = sorted(t for row in rows for t in row["ms"])
    sizes = [volume(row["steady"]) for row in rows]
    info = {
        "n": len(rows),
        "steady_B": median(sizes),
        "range_B": [min(sizes), max(sizes)],
        "packets": median(packets(r["steady"]) for r in rows),
        "p50_ms": round(median(delays), 2),
        "p95_ms": delays[math.ceil(0.95 * len(delays)) - 1],
    }
    for field in (
        "cpu_us",
        "pss_kib",
        "hits",
        "periodic",
        "coalesced_reads",
        "repairs",
        "ack_extended",
        "ack_peak_ms",
        "tail_requeues",
    ):
        if field in rows[0]:
            info[field] = median(r[field] for r in rows)
    if rows[0].get("dropped"):
        info["ninth_ms"] = [r["ms"][8] for r in rows]
    return info


def table(rows):
    grouped = defaultdict(list)
    for row in rows:
        grouped[(row["workload"], row["mode"])].append(row)
    return {f"{key}.{mode}": aggregate(v) for (key, mode), v in sorted(grouped.items())}


def verify(directory, suite):
    rows = read(directory / (suite + ".jsonl"))
    for i, (r, (app, mode)) in enumerate(zip(rows, cases(suite), strict=True), 1):
        case = f"{app}.{i}.{mode}"
        require((r["case"], r["workload"], r["mode"]) == (case, app, mode), case)
        v4 = mode in ("pilot", "v4", "off", "tail")
        require(r.get("temporal_v4", 0) == int(v4), case)
        if suite == "checks":
            require(r["final"] == "ok", case)
            if app == "masks":
                require(
                    r["uppercase"] and r["masked"] and r["silent_keys_sent"] == 72, case
                )
            else:
                require(
                    r["rotated_after_cut"] and r["app"] == app and r["restored_ms"] > 0,
                    case,
                )
            continue
        n = 1 if app == "cycle" else 8 if suite == "trace" else 16
        require(len(r["ms"]) == n and min(r["ms"]) >= 0, case)
        require(r.get("cost_v3", 0) == int(mode not in ("v2", "ssh")), case)
        require(r["via"] == ("ssh" if mode == "ssh" else "relay-session"), case)
        if v4:
            require(
                r["history_v4"] == 1 and ("paced_reads" in r) == (mode != "off"), case
            )
        if mode != "ssh":
            offsets = r["event_offsets"]
            require(
                len(offsets) == n
                and all(a < b for a, b in itertools.pairwise(offsets)),
                case,
            )
            require(0 <= offsets[0] <= offsets[-1] < len(r["lengths"]), case)
        if suite == "loss":
            require(
                r["drop_at"] == 9
                and r["drop_min_bytes"] == 30
                and len(r["dropped"]) == 1,
                case,
            )
            segment = r["lengths"][offsets[8] : offsets[9]]
            require(-r["dropped"][0] in segment and r["trigger_bytes"] in segment, case)
            check_lengths(r["steady"], r["lengths"])
            for k in FIELDS:
                require(
                    r["through_window"][k] == r["opening"][k] + r["steady"][k], case
                )
        else:
            check(r)
    if suite == "checks":
        return rows
    if suite == "trace":
        return {r["case"]: summary(r["timeline"])[0] for r in rows}
    return table(rows)


def verify_clock():
    grouped = defaultdict(list)
    rows = read(HERE.parent / "clock/paired.jsonl")
    for row, (kind, i, mode) in zip(rows, series(), strict=True):
        label = f"{kind}.{i}.{mode}"
        require(row["case"] == label and row["ack_policy"] == mode, label)
        require(row["ack_clock"] == ["base", "timing", "cost"].index(mode), label)
        require(
            row["temporal_v4"] == 1
            and len(row["ms"]) == 16
            and row["period_ms"] == 160,
            label,
        )
        require(len(row["dropped"]) == int(kind == "loss"), label)
        if kind == "loss":
            require(row["drop_at"] == 9 and row["dropped"][0] >= 30, label)
        if kind == "alternating":
            require(row["intervals_ms"] == [118, 165], label)
        # The clock lab saves aggregate relay counters, not a length trace.
        # Endpoint totals include handshakes, but a lost datagram still
        # appears in the relay's downstream count.
        d = row["steady"]
        require(row["udp_meter"] and min(d[k] for k in FIELDS) > 0, label)
        require(
            25 * d["packets_up"] <= d["tx"] <= row["udp_rx"]
            and 25 * d["packets_down"] <= d["rx"] <= row["udp_tx"],
            label,
        )
        require(abs(median(row["ms"]) - row["median"]) <= 0.0051, label)
        grouped[kind + "." + mode].append(row)
    return {name: aggregate(r) for name, r in grouped.items()}


def verify_codec():
    pieces = defaultdict(list)
    for line in (HERE / "codec.txt").read_text().splitlines():
        i, kind, work, elapsed, size = line.split()
        pieces[work, kind].append((int(i), int(elapsed), int(size)))
    out = {}
    for work in ("echo", "redraw", "move"):
        before, after = [pieces[work, k] for k in ("before", "after")]
        require(
            [r[0] for r in before] == [r[0] for r in after] == list(range(1, 7)), work
        )
        require(len({size for _, _, size in before + after}) == 1, work)
        out[work] = [median(ns for _, ns, _ in trials) for trials in (before, after)]
    return out


def verify_recovery():
    rows = read(HERE / "pool-final.jsonl")
    require(
        len(rows) == 7 and [r["slots"] for r in rows[:4]] == [1, 2, 4, 8], "pool sample"
    )
    require(rows[4]["rotated_after_cut"] and rows[4]["independent_close"], "cut")
    require(
        rows[5]["expired"]
        and rows[6]["recovered_final_screen"]
        and rows[6]["independent_close"],
        "pool EOF",
    )
    (eof,) = read(HERE / "eof.jsonl")
    (idle,) = read(HERE / "idle.jsonl")
    require(eof["recovered_final_screen"] and eof["final"] == "ok", "EOF")
    require(
        idle["same_pty"] and 29 <= idle["idle_s"] <= 36 and idle["final"] == "ok",
        "idle",
    )
    return {"pool": rows, "eof": eof, "idle": idle}


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument(
        "suites",
        nargs="*",
        default=[
            "main",
            "tuned",
            "cooldown",
            "final",
            "cycles",
            "trace",
            "loss",
            "compat",
            "checks",
            "clock",
            "codec",
            "recovery",
        ],
    )
    special = {
        "clock": verify_clock,
        "codec": verify_codec,
        "recovery": verify_recovery,
    }
    results = {}
    for suite in ap.parse_args().suites:
        results[suite] = special[suite]() if suite in special else verify(HERE, suite)
    print(json.dumps(results, indent=2))
