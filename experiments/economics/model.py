"""Recompute the ReTern session cost model from saved counters. Python 3.11+."""

import argparse
import json
import math
from collections import Counter
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
APPS = ("echo", "paste", "scroll", "nvim", "codex", "claude")
VIA = ("relay-session", "ssh")
FIELDS = ("tx", "rx", "packets_up", "packets_down")


def read(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def require(ok, why):
    if not ok:
        raise ValueError(why)


def packets(d):
    return d["packets_up"] + d["packets_down"]


def volume(d, header=0):
    return d["tx"] + d["rx"] + header * packets(d)


def check_lengths(d, lengths):
    require(all(type(x) is int and abs(x) >= 25 for x in lengths), "short datagram")
    for sign, b, n in ((1, "tx", "packets_up"), (-1, "rx", "packets_down")):
        sizes = [x * sign for x in lengths if x * sign > 0]
        require((sum(sizes), len(sizes)) == (d[b], d[n]), "UDP accounting")


def check(row):
    label = (row["via"], row["app"], len(row["ms"]))
    require(abs(median(row["ms"]) - row["median"]) <= 0.0051, label)
    require(row["period_ms"] == 80 and row["observer"] == "buffered", label)
    require(
        row["input_bytes_per_sample"] == (48 if row["app"] == "paste" else 1), label
    )
    phases = [row["opening"], row["steady"]]
    if "idle" in row:
        phases.append(row["idle"])
        require(row["idle_ms"] >= 24000 and label[1:] == ("echo", 16), label)
    total = row["through_window"]
    for k in FIELDS:
        require(
            min(d[k] for d in phases) >= 0 and sum(d[k] for d in phases) == total[k],
            label,
        )
    require(
        row["cpu_us"] >= 0 and row["pss_kib"] > 0 and row["mac"]["cpu_ms"] >= 0, label
    )
    if row["via"] == VIA[0]:
        require(not row["dropped"] and row["max_weak"] < 32, label)
        check_lengths(row["steady"], row["lengths"])
        if "idle" in row:
            check_lengths(row["idle"], row["idle_lengths"])
        for k, server in (("tx", "udp_rx"), ("rx", "udp_tx")):
            require(total[k] + row["exit_udp"][k] == row[server], label)
    else:
        require(row["via"] == "ssh" and "lengths" not in row, label)


def crossing(fee, savings):
    """Positive integer n such that fee - n*savings <= 0, closed endpoints."""
    if savings > 0:
        return [max(1, math.ceil(fee / savings)), None]
    if savings == 0:
        return [1, None] if fee <= 0 else []
    upper = math.floor(fee / savings)
    return [1, upper] if upper >= 1 else []


def profile(train, test, h):
    def med(f):
        return median(f(r) for r in train)

    first = med(lambda r: volume(r["opening"], h))
    block = med(lambda r: volume(r["steady"], h))
    actual = volume(test["through_window"], h)
    predicted = first + 3 * block
    times = sorted(t for r in train for t in r["ms"])
    return {
        "open": first,
        "block": block,
        "per_event": block / 16,
        "total16": med(lambda r: volume(r["through_window"], h)),
        "range16": [
            min(volume(r["steady"], h) for r in train),
            max(volume(r["steady"], h) for r in train),
        ],
        "tx16": med(lambda r: r["steady"]["tx"]),
        "rx16": med(lambda r: r["steady"]["rx"]),
        "packets16": med(lambda r: packets(r["steady"])),
        "p50_ms": round(median(times), 3),
        "p95_ms": times[math.ceil(len(times) * 0.95) - 1],
        "client_us": med(lambda r: r["cpu_us"]) / 16,
        "pss_kib": med(lambda r: r["pss_kib"]),
        "mac_command_ms": med(lambda r: r["mac"]["cpu_ms"]),
        "predicted48": predicted,
        "actual48": actual,
        "error_pct": round(100 * (predicted / actual - 1), 2),
        "predicted_steady48": 3 * block,
        "actual_steady48": volume(test["steady"], h),
        "steady_error_pct": round(100 * (3 * block / volume(test["steady"], h) - 1), 2),
        "exit_udp": med(lambda r: volume(r["exit_udp"], h))
        if "exit_udp" in test
        else None,
    }


def envelope(fused=False, display_offset=1, ack_sizes=(5, 5)):
    """Conditional clean pair, as sent by pinned Quinn with small writes and LEN."""
    require(1 <= display_offset < 16384, "display offset outside example")
    require(
        len(ack_sizes) == 2 and all(x == 0 or x >= 5 for x in ack_sizes), "ACK width"
    )
    short = 1 + 4 + 1 + 16
    control = 1 + 1 + 2 + 1 + 1  # type, id, offset, LEN, application octet
    display = 1 + 1 + (1 if display_offset < 64 else 2) + 1 + 1
    return (
        short + control + ack_sizes[0],
        short + display + (0 if fused else control) + ack_sizes[1],
    )


def scroll_slope(trials, header):
    """Estimate recurring cost before observing the longer run.

    The controlled scroll app writes 22 lines once, then shifts 21 and
    introduces one new line. Use one modal datagram per direction per
    recurring edit. This proxy assumes regular pacing and no sustained loss.
    """
    sizes = [x for r in trials for x in r["lengths"]]
    modes = [
        Counter(s * x for x in sizes if x * s > 0).most_common(1)[0][0] for s in (1, -1)
    ]
    return modes, sum(modes) + 2 * header


def past_runs():
    prior = {}
    for name in ("echo", "ack", "rtt"):
        rows = read(HERE.parent / name / "measurements.jsonl")
        traces = [r for r in rows if "lengths" in r]
        for r in traces:
            check_lengths(r["steady"], r["lengths"])
        prior[name] = {"rows": len(rows), "udp_windows": len(traces)}
        if name == "ack":
            for group in ("fast", "slow", "loss", "long"):
                prior[name][group] = {}
                for mode in ("base", "adaptive", "fixed", "ssh"):
                    subset = [
                        r
                        for r in rows
                        if r["case"].split("-")[0].rstrip("0123456789") == group
                        and r["case"].split("-")[1] == mode
                    ]
                    if not subset:
                        continue
                    prior[name][group][mode] = {
                        "n": len(subset),
                        "bytes": median(volume(r["steady"]) for r in subset),
                        "packets": median(packets(r["steady"]) for r in subset),
                        "median_ms": median(r["median"] for r in subset),
                        "ninth_ms": median(r["ms"][8] for r in subset)
                        if group == "loss"
                        else None,
                    }
    prior["resume"] = {}
    rows = read(ROOT / "results/session2/handshake.jsonl")
    for mode in ("v1", "full", "fast"):
        group = [r for r in rows if r["mode"] == mode]
        require(
            len(group) == 6 and all(r["stale_denied"] for r in group),
            "handshake sample",
        )
        prior["resume"][mode] = {
            k: median(r[k] for r in group) for k in ("resume_udp_B", "resume_ms")
        }
    return prior


def model(rows):
    for r in rows:
        check(r)
    expected = Counter(
        {
            (app, via, n, False): 3 if n == 16 else 1
            for app in APPS
            for via in VIA
            for n in (16, 48)
        }
    )
    expected.update({("echo", via, 16, True): 3 for via in VIA})
    require(
        Counter((r["app"], r["via"], len(r["ms"]), "idle" in r) for r in rows)
        == expected,
        "expected three 16-event runs, one 48-event holdout and three idle runs per side",
    )
    result = {
        "runs": len(rows),
        "inputs": sum(len(r["ms"]) for r in rows),
        "prior": past_runs(),
        "idle": {},
        "payload": {},
        "ipv4_scenario": {},
    }
    for via in VIA:
        idle = [r for r in rows if "idle" in r and r["via"] == via]
        rates = [volume(r["idle"]) * 1000 / r["idle_ms"] for r in idle]
        result["idle"][via] = {
            "bytes": [volume(r["idle"]) for r in idle],
            "packets": [packets(r["idle"]) for r in idle],
            "B_s": round(median(rates), 4),
            "cpu_us_s": round(
                median(r["idle_cpu_us"] * 1000 / r["idle_ms"] for r in idle), 2
            ),
        }
    q = result["idle"][VIA[0]]["B_s"]
    result["idle"]["fast_equivalent_s"] = (
        round(result["prior"]["resume"]["fast"]["resume_udp_B"] / q, 2) if q else None
    )
    for scenario, headers in (("payload", (0, 0)), ("ipv4_scenario", (28, 40))):
        for app in APPS:
            pair = {}
            for via, h in zip(VIA, headers, strict=True):
                trials = [
                    r
                    for r in rows
                    if r["app"] == app and r["via"] == via and "idle" not in r
                ]
                train = [r for r in trials if len(r["ms"]) == 16]
                (test,) = [r for r in trials if len(r["ms"]) == 48]
                pair[via] = profile(train, test, h)
            a, b = [pair[v] for v in VIA]
            fee, savings = a["open"] - b["open"], b["per_event"] - a["per_event"]
            pair.update(
                fee=fee,
                saving_per_event=savings,
                eligible_n=crossing(fee, savings),
                steady_pct=round(100 * (a["block"] / b["block"] - 1), 2),
                correct_sign48=(fee - 48 * savings <= 0)
                == (a["actual48"] <= b["actual48"]),
            )
            if app == "scroll":
                learn = [
                    r
                    for r in rows
                    if r["app"] == app
                    and r["via"] == VIA[0]
                    and len(r["ms"]) == 16
                    and "idle" not in r
                ]
                modes, slope = scroll_slope(learn, headers[0])
                fixed = a["block"] - 16 * slope
                forecast = fixed + 48 * slope
                pair["first_screen"] = {
                    "modes": modes,
                    "slope": slope,
                    "fixed_estimate": fixed,
                    "steady48": forecast,
                    "error_pct": round(100 * (forecast / a["actual_steady48"] - 1), 2),
                    "eligible_n": crossing(fee + fixed, b["per_event"] - slope),
                }
            result[scenario][app] = pair
    echo = [
        r
        for r in rows
        if r["app"] == "echo"
        and r["via"] == VIA[0]
        and "idle" not in r
        and len(r["ms"]) == 16
    ]
    lens = [v for r in echo for v in r["lengths"]]
    result["echo"] = {
        "native_min_ack": envelope(),
        "fused_min_ack": envelope(True),
        "native_typical": envelope(ack_sizes=(6, 6)),
        "fused_typical": envelope(True, ack_sizes=(6, 6)),
        "packet_counts": Counter(map(str, lens)),
        "total": sum(map(abs, lens)),
        "packets": len(lens),
        "envelope_B": 22 * len(lens),
        "events": sum(len(r["ms"]) for r in echo),
    }
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--source", type=Path, default=HERE / "measurements.jsonl")
    p.add_argument("--json", action="store_true")
    args = p.parse_args()
    data = model(read(args.source))
    if args.json:
        print(json.dumps(data, indent=2, sort_keys=True, allow_nan=False))
        return
    print(data["runs"], "runs,", data["inputs"], "events")
    for key in ("payload", "ipv4_scenario"):
        print(
            key,
            "ReTern / SSH  |  cold B, B/16, through16 B, predicted48 B, actual48 B, eligible n",
        )
        for app, pair in data[key].items():
            print(
                app,
                *(
                    "/".join(str(pair[v][k]) for v in VIA)
                    for k in ("open", "block", "total16", "predicted48", "actual48")
                ),
                pair["eligible_n"],
            )
    print("idle", data["idle"])
    print("echo", data["echo"])


if __name__ == "__main__":
    main()
