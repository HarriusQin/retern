"""Check phase coverage and summarize a cost_matrix.py run, without a network."""

import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

from cost import total
from cost_matrix import cases


def size(row):
    return row["tx"] + row["rx"]


def packets(row):
    return row["packets_up"] + row["packets_down"]


def phase_size(row):
    if total(row["tcp"], row["udp"]) != row["combined"]:
        raise ValueError("broken transport accounting")
    return size(row["combined"])


def summarize(items):
    def avg(func):
        return round(statistics.mean(map(func, items)), 3)

    keys = sorted(t for x in items for t in x["ms"])
    result = {
        "samples": len(keys),
        "ready_ms": avg(lambda x: x["ready_ms"]),
        "opening": avg(lambda x: phase_size(x["opening"])),
        "window": avg(lambda x: phase_size(x["window"])),
        "packets": avg(lambda x: packets(x["window"]["combined"])),
        "window_with_min_ipv4_headers": avg(
            lambda x: (
                phase_size(x["window"])
                + 40 * packets(x["window"]["tcp"])
                + 28 * packets(x["window"]["udp"])
            )
        ),
        "p50_ms": round(statistics.median(keys), 3),
        "p95_ms": keys[(95 * len(keys) - 1) // 100],
        "cpu_us_key": avg(lambda x: x["cpu_us"] / len(x["ms"])),
        "pss_kib": avg(lambda x: x["pss_kib"]),
        "mac_cpu_ms": avg(lambda x: x["mac"]["cpu_ms"]),
        "mac_peak_kib": avg(lambda x: x["mac"]["maxrss_kib"]),
    }
    if "frames" in items[0]:
        for key in (
            "frames",
            "repairs",
            "state_bytes",
            "encode_p50_us",
            "encode_p95_us",
        ):
            result[key] = round(statistics.mean(x[key] for x in items), 3)
    if "template_hits" in items[0]:
        for key in (
            "template_attempts",
            "template_hits",
            "template_linear",
            "template_saved",
        ):
            result[key] = round(statistics.mean(x[key] for x in items), 3)
        attempts = sum(x["template_attempts"] for x in items)
        result["us_attempt"] = (
            round(sum(x["template_ns"] for x in items) / attempts / 1000, 3)
            if attempts
            else None
        )
        result["same_frame_v4"] = result["template_saved"] + result["state_bytes"]
    if "master_traffic" in items[0]:
        result["master_bytes"] = avg(lambda x: size(x["master_traffic"]))
        result["master_ms"] = avg(lambda x: x["master_ms"])
    if "idle" in items[0]:
        result["idle_bytes"] = avg(lambda x: phase_size(x["idle"]))
        result["idle_cpu_us"] = avg(lambda x: x["idle_cpu_us"])
    return result


def read(folder, phase):
    expected = {(i, a, m) for i, a, m, _ in cases(phase)}
    groups = defaultdict(list)
    for line in (folder / f"{phase}.jsonl").read_text().splitlines():
        x = json.loads(line)
        expected.remove((x["round"], x["app"], x["via"]))
        if len(x["ms"]) != (12 if phase == "idle" else 32):
            raise ValueError("unexpected sample count")
        if x["via"].startswith("relay") and x["verified"] != x["frames"]:
            raise ValueError("incomplete state receipt")
        if phase == "audit":
            fields = ("same", "moved", "text_only", "style_only", "both")
            if (
                x["audit_cells"] != sum(x["audit_" + key] for key in fields)
                or x["audit_frames"] != x["frames"]
            ):
                raise ValueError("invalid audit")
        groups[x["app"], x["via"]].append(x)
    if expected:
        raise ValueError(f"incomplete experiment {expected}")
    if phase == "audit":
        return {
            a: {k: v for k, v in xs[0].items() if k.startswith("audit_")}
            for (a, _), xs in groups.items()
        }
    return {f"{a}/{mode}": summarize(items) for (a, mode), items in groups.items()}


if __name__ == "__main__":
    folder = Path(sys.argv[1] if len(sys.argv) > 1 else "results/cost")
    result = {
        p: read(folder, p) for p in ("bench", "idle", "mux", "audit", "v5", "claude")
    }
    print(json.dumps(result, indent=2))
