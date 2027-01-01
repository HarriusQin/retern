"""Validate policy experiment records and recompute the published tables."""

import argparse
import itertools
import json
import math
import sys
from collections import Counter
from pathlib import Path
from statistics import median

from collect import APPS, HERE, order

sys.path.insert(0, str(HERE.parent / "economics"))
from model import FIELDS, check, check_lengths, envelope, packets, read, require, volume

SUITES = ("pilot", "main", "tuned", "ab", "loss", "long", "checks", "confirm", "draft")


def validate(case, mode, args, r, suite):
    require((r["case"], r["mode"]) == (case, mode), case)
    active = mode in ("v3", "separate")
    require(r.get("cost_v3", 0) == int(active), case)
    if suite == "checks":
        require(r["final"] == "ok" and "other_client" not in r, case)
        if case == "masks":
            require(r["uppercase"] and r["masked"] and r["combined"] > 0, case)
            require(r["silent_keys_sent"] == 72, case)
        else:
            require(r["app"] == case.split(".")[1] and r["rotated_after_cut"], case)
            require(r["restored_ms"] > 0 and r["resume_udp_B"] > 0, case)
            if r["app"] == "echo":
                require(r["stale_denied"], case)
        return
    app, n, period, drop = args
    require((r["app"], len(r["ms"]), r["period_ms"]) == (app, n, period), case)
    require(r["via"] == ("ssh" if mode == "ssh" else "relay-session"), case)
    require(min(r["ms"]) >= 0 and r["observer"] == "buffered", case)
    if not drop:
        check(r)
    else:
        require(r["drop_at"] == drop and r["drop_min_bytes"] == 30, case)
        require(len(r["dropped"]) == 1 and r["dropped"][0] >= 30, case)
        require(r["max_weak"] < 32 and r["drop_delay_ms"] >= 0, case)
        check_lengths(r["steady"], r["lengths"])
        for k in FIELDS:
            require(r["opening"][k] + r["steady"][k] == r["through_window"][k], case)
        for k, total in (("tx", "udp_rx"), ("rx", "udp_tx")):
            require(r["through_window"][k] + r["exit_udp"][k] == r[total], case)
    if mode == "ssh":
        return
    starts = r["event_offsets"]
    require(len(starts) == n and 0 <= starts[0] <= starts[-1] < len(r["lengths"]), case)
    require(all(a < b for a, b in itertools.pairwise(starts)), case)
    if drop:
        segment = r["lengths"][starts[drop - 1] : starts[drop]]
        require(-r["dropped"][0] in segment and r["trigger_bytes"] in segment, case)
    if mode != "v3":
        require(r.get("inline_frames", 0) == 0, case)
    if active:
        require(r["searches"] >= r["references"] >= r["shared"], case)
        require(r["mtu_rescued"] <= r["references"] and r["ref_saved"] >= 0, case)
        require(r["search_ns"] >= 0 and r["inline_frames"] >= 0, case)
    else:
        require(r.get("combined", 0) == 0, case)


def inner(r):
    # Exclude the first event and the last interval with the drain tail.
    offsets = r["event_offsets"]
    sizes = r["lengths"][offsets[1] : offsets[-1]]
    return sum(map(abs, sizes)) / (len(offsets) - 2)


def echo_pairs(rows, fused):
    # Only count a clean upload followed by one download. This classification
    # uses datagram directions and boundaries, not guesses about ciphertext.
    trials = Counter()
    total = 0
    for r in rows:
        offsets = r["event_offsets"]
        for start, end in itertools.pairwise(offsets[1:]):
            total += 1
            segment = r["lengths"][start:end]
            if len(segment) == 2 and segment[0] > 0 > segment[1]:
                trials[sum(map(abs, segment))] += 1
    return {
        "interior_intervals": total,
        "paired_intervals": sum(trials.values()),
        "observed_pair_B": dict(sorted(trials.items())),
        "model_B_with_two_5B_ACKs": sum(envelope(fused=fused)),
    }


def comparison(rows_by_case, apps=APPS, modes=("v2", "v3", "ssh")):
    result = {}
    for app in apps:
        for mode in modes:
            rows = [rows_by_case[f"{app}.{i}.{mode}"] for i in (1, 2, 3)]
            times = sorted(t for r in rows for t in r["ms"])
            sizes = [volume(r["steady"]) for r in rows]
            info = {
                "opening_B": median(volume(r["opening"]) for r in rows),
                "through_window_B": median(volume(r["through_window"]) for r in rows),
                "steady_B": median(sizes),
                "range_B": [min(sizes), max(sizes)],
                "steady_packets": median(packets(r["steady"]) for r in rows),
                "p50_ms": round(median(times), 2),
                "p95_ms": times[math.ceil(0.95 * len(times)) - 1],
                "client_us": median(r["cpu_us"] for r in rows),
                "pss_KiB": median(r["pss_kib"] for r in rows),
                "mac_command_ms": median(r["mac"]["cpu_ms"] for r in rows),
            }
            if app == "echo" and mode != "ssh":
                info["echo_pairs"] = echo_pairs(rows, mode == "v3")
            if mode in ("v3", "separate"):
                info["sum_across_runs"] = {
                    k: sum(r[k] for r in rows)
                    for k in (
                        "combined",
                        "inline_frames",
                        "searches",
                        "skipped",
                        "ref_saved",
                        "search_ns",
                        "mtu_rescued",
                        "rejections",
                        "risk_refused",
                        "repairs",
                    )
                }
                info["sum_across_runs"]["references"] = sum(
                    r["references"] for r in rows
                )
            result[f"{app}.{mode}"] = info
    return result


def summarize(data):
    result = {
        "counts": {k: len(v) for k, v in data.items()},
        "main": comparison(data["main"]),
        "tuned": comparison(data["tuned"]),
        "draft": comparison(data["draft"], ("claude",), ("v2", "v3", "separate")),
    }
    result["ab"] = {}
    for case, r in data["ab"].items():
        if r["mode"] != "v3":
            continue
        other = data["ab"][case.removesuffix("v3") + "separate"]
        result["ab"][case] = {
            "inline_frames": r["inline_frames"],
            "saved_B": volume(other["steady"]) - volume(r["steady"]),
            "repairs": [r["repairs"], other["repairs"]],
            "p95_ms": [r["p95"], other["p95"]],
        }
    result["loss"] = {
        k: {
            "dropped_B": r["dropped"][0],
            "key9_ms": r["ms"][8],
            "repairs": r["repairs"],
        }
        for k, r in data["loss"].items()
    }
    result["long"] = {}
    for case, r in data["long"].items():
        rows = [
            x
            for x in data["main"].values()
            if (x["app"], x["mode"]) == (r["app"], r["mode"])
        ]
        block = result["main"][case]["steady_B"]
        slope = median(map(inner, rows))
        result["long"][case] = {
            "predicted_3x_B": 3 * block,
            "predicted_inner_B": round(block + 32 * slope, 1),
            "observed_B": volume(r["steady"]),
            "inner_B_per_event": round(slope, 2),
            "skipped": r.get("skipped", 0),
            "p95_ms": r["p95"],
        }
    result["checks"] = data["checks"]
    result["confirm_B"] = {k: volume(r["steady"]) for k, r in data["confirm"].items()}
    return result


def load(directory):
    data = {}
    for suite in SUITES:
        rows = read(directory / (suite + ".jsonl"))
        for (case, mode, args), row in zip(order(suite), rows, strict=True):
            validate(case, mode, args, row, suite)
        data[suite] = {row["case"]: row for row in rows}
        require(len(rows) == len(data[suite]), suite)
    legacy = directory / "compat.jsonl"
    if legacy.exists():
        v1, client, server = read(legacy)
        require(v1["case"] == "v1" and v1["via"] == "relay-session1", "v1")
        require(v1["state_bytes"] > 0 and len(v1["ms"]) == 3, "v1 marker")
        for peer, r in (("client", client), ("server", server)):
            require(r["case"] == f"old_{peer}" and r["fallback"] == "v2", peer)
            require(
                r["final"] == "ok" and r["stale_denied"] and r["resume_ms"] > 0, peer
            )
            require(r.get("other_client", False) == (peer == "client"), peer)
        data["compat"] = [v1, client, server]
    return data


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", type=Path, default=HERE)
    print(json.dumps(summarize(load(parser.parse_args().directory)), indent=2))
