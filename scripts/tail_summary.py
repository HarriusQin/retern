"""Validate current and baseline workloads separately, then summarize the tails."""

import json
import sys
from collections import defaultdict
from itertools import product
from pathlib import Path
from statistics import mean, median

from predict_summary import APPS


def read(folder, name):
    return [
        json.loads(s) for s in (folder / (name + ".jsonl")).read_text().splitlines()
    ]


def validate(row, samples, period):
    if (
        row.get("observer") != "buffered"
        or len(row["ms"]) != samples
        or row.get("period_ms") != period
        or min(row["ms"]) < 0
        or min(row["steady"].values()) < 0
        or row["input_bytes_per_sample"] != (48 if row["app"] == "paste" else 1)
    ):
        raise ValueError("different workload or observer")
    if row["via"] == "mosh" and (
        row["prediction"] != "adaptive" or not row["udp_meter"]
    ):
        raise ValueError("wrong Mosh configuration")
    if row["via"] != "relay-v7":
        if row["via"] not in ("mosh", "ssh") or "display" in row:
            raise ValueError("unexpected transport")
        return
    if (
        not row["confirmed_final"]
        or row["verified"] != row["frames"]
        or row["guard_rejects"]
        or not row["udp_meter"]
        or row["local_bytes"] <= 0
    ):
        raise ValueError("unverified session")
    if row["display"] == "confirmed":
        if "preview" in row:
            raise ValueError("unexpected previews")
        return
    p = row["preview"]
    observed = row["preview_pty_ms"]
    if (
        row["display"] not in ("predict", "fast")
        or len(observed) != samples
        or sum(t is not None for t in observed) != p["predicted"]
        or p["predicted"]
        != sum(p[k] for k in ("confirmed", "corrected", "expired", "cancelled"))
        or (row["app"] == "paste" and p["predicted"])
        or row["all_previews_confirmed"] != (p["predicted"] == p["confirmed"])
    ):
        raise ValueError("inconsistent preview totals")


def aggregate(rows):
    ms = sorted(v for r in rows for v in r["ms"])
    data = {
        "n": len(ms),
        "first_ms": [r["ms"][0] for r in rows],
        "p50_ms": round(median(ms), 3),
        "p95_ms": ms[(95 * len(ms) - 1) // 100],
        "p99_ms": ms[(99 * len(ms) - 1) // 100],
        "under_1ms": sum(v < 1 for v in ms),
        "payload_B": round(
            mean(r["steady"]["tx"] + r["steady"]["rx"] for r in rows), 2
        ),
        "packets": round(
            mean(r["steady"]["packets_up"] + r["steady"]["packets_down"] for r in rows),
            2,
        ),
    }
    if "preview" in rows[0]:
        data["preview"] = {
            k: sum(r["preview"][k] for r in rows) for k in rows[0]["preview"]
        }
        data["local_B"] = mean(r["local_bytes"] for r in rows)
    return data


def paired(rows):
    expected = set(product((1, 2), APPS, ("fast", "predict", "mosh", "ssh")))
    groups = defaultdict(list)
    for row in rows:
        validate(row, 32, 80)
        key = (row["round"], row["app"], row.get("display", row["via"]))
        if (
            key not in expected
            or row.get("dropped")
            or "quick_ack" in row
            or "early_repairs" in row
            or "pause_every" in row
        ):
            raise ValueError(f"duplicate or altered comparison {key}")
        expected.remove(key)
        groups["/".join(key[1:])].append(row)
    if expected:
        raise ValueError("missing comparison sessions")
    return {k: aggregate(v) for k, v in groups.items()}


def network(rows):
    expected = set(product((1, 2, 3), ("loss", "fast", "normal", "gap"), (15, 40)))
    groups = defaultdict(list)
    for row in rows:
        case = row["case"]
        ack = row["ack_request_ms"]
        key = (row["round"], case, ack)
        if (
            key not in expected
            or row["app"] != "echo"
            or row["via"] != "relay-v7"
            or "early_repairs" in row
            or "pause_every" in row
            or (ack == 15) != bool(row.get("quick_ack"))
        ):
            raise ValueError(f"unexpected transport trial {key}")
        expected.remove(key)
        drop = case in ("loss", "gap")
        validate(row, 12 if drop else 32, 260 if drop else 25 if case == "fast" else 80)
        if (
            row["display"]
            != {
                "loss": "confirmed",
                "gap": "fast",
                "normal": "predict",
                "fast": "predict",
            }[case]
        ):
            raise ValueError("wrong observer mode")
        if drop:
            if (
                row["drop_at"] != 7
                or row["drop_min_bytes"] != 33
                or len(row["dropped"]) != 1
                or row["dropped"][0] < 33
                or not 0 <= row["drop_delay_ms"] < 260
            ):
                raise ValueError("drop missed the target")
            if case == "gap" and (
                row["preview_pty_ms"][6] is None or "withdraw_ms" not in row
            ):
                raise ValueError("unobserved withdrawal window")
            if case == "gap":
                start, end = row["withdraw_ms"], row.get("reappear_ms")
                if (start is None) != (end is None) or (
                    start is not None and not row["ms"][6] <= start <= end
                ):
                    raise ValueError("invalid withdrawal or recovery time")
        elif row["dropped"]:
            raise ValueError("unexpected drop")
        groups[case + "/" + str(ack)].append(row)
    if expected:
        raise ValueError("missing network trials")
    result = {}
    for k, runs in groups.items():
        data = aggregate(runs)
        if runs[0]["dropped"]:
            data["key7_ms"] = [r["ms"][6] for r in runs]
            data["key7_median_ms"] = median(data["key7_ms"])
        if runs[0]["case"] == "gap":
            data["gaps_ms"] = [
                round(r["reappear_ms"] - r["withdraw_ms"], 2)
                if r["withdraw_ms"] is not None
                else None
                for r in runs
            ]
        result[k] = data
    return result


def summary(folder):
    main = read(folder, "paired")
    result = {
        "paired": paired(main),
        "single_keys": {
            mode: aggregate(
                [
                    r
                    for r in main
                    if r["app"] != "paste" and r.get("display", r["via"]) == mode
                ]
            )
            for mode in ("fast", "predict", "mosh", "ssh")
        },
        "ack": network(read(folder, "network")),
    }
    for name in ("pause", "combined"):
        rows = read(folder, name)
        keys = set(APPS) if name == "combined" else {"fast", "predict"}
        data = {}
        for row in rows:
            validate(row, 32, 80)
            key = row["app"] if name == "combined" else row["display"]
            if key not in keys or row.get("dropped"):
                raise ValueError("wrong additional trial")
            keys.remove(key)
            if name == "combined":
                if (
                    row.get("quick_ack") != 1
                    or "early_repairs" not in row
                    or row["display"] != "fast"
                    or "pause_every" in row
                ):
                    raise ValueError("missing recovery options")
            elif (
                row["app"] != "echo"
                or row.get("pause_every") != 8
                or "quick_ack" in row
                or "early_repairs" in row
            ):
                raise ValueError("wrong pause trial")
            data[key] = aggregate([row])
        if keys:
            raise ValueError("missing additional trials")
        result[name] = data
    return result


if __name__ == "__main__":
    print(
        json.dumps(
            summary(Path(sys.argv[1] if len(sys.argv) > 1 else "results/tail")),
            indent=2,
            sort_keys=True,
        )
    )
