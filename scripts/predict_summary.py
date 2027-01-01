"""Validate and aggregate paired first-visible PTY measurements offline."""

import json
import sys
from itertools import product
from pathlib import Path
from statistics import mean, median

from compare import check_observers

APPS = ("echo", "nvim", "codex", "claude", "paste")
MODES = ("confirmed", "predict", "ssh", "mosh")


def summary(records):
    records = list(records)
    check_observers(records)
    expected = set(product((1, 2), APPS, MODES))
    groups = {key: [] for key in product(APPS, MODES)}
    for row in records:
        mode = row.get("display", row["via"])
        key = (row["round"], row["app"], mode)
        if key not in expected:
            raise ValueError(f"unexpected trial {key}")
        expected.remove(key)
        if (
            row["period_ms"] != 80
            or len(row["ms"]) != 32
            or "pause_every" in row
            or "quick_ack" in row
            or "early_repairs" in row
            or row.get("dropped")
            or row["input_bytes_per_sample"] != (48 if row["app"] == "paste" else 1)
            or min(row["steady"].values()) < 0
        ):
            raise ValueError(f"wrong workload {key}")
        if mode in ("confirmed", "predict"):
            if (
                row["via"] != "relay-v7"
                or not row["udp_meter"]
                or row["frames"] != row["verified"]
                or row["guard_rejects"]
                or not row["confirmed_final"]
                or row["local_bytes"] <= 0
            ):
                raise ValueError(f"unverified trial {key}")
            if mode == "predict":
                p = row["preview"]
                if (
                    p["predicted"]
                    != sum(
                        p[k] for k in ("confirmed", "corrected", "expired", "cancelled")
                    )
                    or len(row["preview_pty_ms"]) != 32
                    or (p["predicted"] != 0 and row["app"] == "paste")
                    or row["all_previews_confirmed"]
                    != (p["predicted"] == p["confirmed"])
                ):
                    raise ValueError(f"inconsistent previews {key}")
            elif "preview" in row:
                raise ValueError("previews on a confirmed-only display")
        elif mode == "mosh" and (
            row["prediction"] != "adaptive" or not row["udp_meter"]
        ):
            raise ValueError("wrong Mosh configuration")
        groups[row["app"], mode].append(row)
    if expected:
        raise ValueError(f"missing {len(expected)} trials")
    result = {}
    for (app, mode), runs in groups.items():
        ms = sorted(v for row in runs for v in row["ms"])
        data = {
            "samples": len(ms),
            "p50_ms": round(median(ms), 3),
            "p95_ms": ms[(95 * len(ms) - 1) // 100],
            "under_1ms": sum(v < 1 for v in ms),
            "under_10ms": sum(v < 10 for v in ms),
            "payload_B": mean(r["steady"]["tx"] + r["steady"]["rx"] for r in runs),
        }
        if mode in ("confirmed", "predict"):
            data["local_B"] = mean(r["local_bytes"] for r in runs)
        if mode == "predict":
            data["preview"] = {
                k: sum(r["preview"][k] for r in runs) for k in runs[0]["preview"]
            }
            times = [t for r in runs for t in r["preview_pty_ms"] if t is not None]
            data["observed_previews"] = len(times)
            data["pty_p50_ms"] = round(median(times), 4) if times else None
            data["pty_p95_ms"] = (
                sorted(times)[(95 * len(times) - 1) // 100] if times else None
            )
        result[app + "/" + mode] = data
    return result


if __name__ == "__main__":
    file = Path(sys.argv[1] if len(sys.argv) > 1 else "results/predict/paired.jsonl")
    print(
        json.dumps(
            summary(map(json.loads, file.read_text().splitlines())),
            indent=2,
            sort_keys=True,
        )
    )
