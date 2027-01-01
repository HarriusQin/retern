"""Verify all comparison cells and recompute the two-round means offline."""

import json
import sys
from collections import defaultdict
from pathlib import Path
from statistics import mean, median

from compare import cases, check_observers, validate


def summarize(rows):
    mode = rows[0]["via"]
    values = sorted(x for row in rows for x in row["ms"])
    base = 28 if mode in ("relay-v7", "mosh") else 40
    steady = [row["steady"] for row in rows]
    tx, rx, up, down = (
        mean(r[k] for r in steady) for k in ("tx", "rx", "packets_up", "packets_down")
    )
    return {
        "samples": len(values),
        "tx_B": tx,
        "rx_B": rx,
        "window_B": tx + rx,
        "packets_up": up,
        "packets_down": down,
        "min_ipv4_B": tx + rx + base * (up + down),
        "p50_ms": round(median(values), 3),
        "p95_ms": values[(95 * len(values) - 1) // 100],
        "max_ms": values[-1],
        "repairs": sum(row.get("repairs", 0) for row in rows)
        if mode == "relay-v7"
        else None,
    }


def group(rows, tcp=False):
    rows = list(rows)
    check_observers(rows)
    expected = set(cases(tcp))
    result = defaultdict(list)
    for row in rows:
        key = (row["round"], row["app"], row["via"])
        if key not in expected:
            raise ValueError(f"duplicate or unexpected run {key}")
        expected.remove(key)
        validate(row, 32)
        if (
            row["gap_ms"] != 25
            or row["input_bytes_per_sample"] != (48 if row["app"] == "paste" else 1)
            or row.get("dropped")
        ):
            raise ValueError("different workload")
        result[row["app"] + "/" + row["via"]].append(row)
    if expected:
        raise ValueError(f"missing {len(expected)} runs")
    return {key: summarize(items) for key, items in result.items()}


def read(path):
    return list(map(json.loads, path.read_text().splitlines()))


def loss_summary(rows):
    rows = list(rows)
    check_observers(rows)
    expected = {(i, mode) for i in range(1, 4) for mode in ("mosh", "relay-v7")}
    output = defaultdict(list)
    for row in rows:
        validate(row, 12)
        key = (row["round"], row["via"])
        if (
            key not in expected
            or row["app"] != "paste"
            or row["drop_at"] != 7
            or len(row["dropped"]) != 1
            or row.get("trigger_bytes", 0) < 48
        ):
            raise ValueError("invalid single-drop case")
        expected.remove(key)
        samples = row["ms"]
        output[row["via"]].append(
            {
                "lost_B": row["dropped"][0],
                "trigger_B": row["trigger_bytes"],
                "affected_ms": samples[6],
                "other_p50_ms": round(median(samples[:6] + samples[7:]), 3),
            }
        )
    if expected:
        raise ValueError("missing single-drop cases")
    return output


def summary(folder):
    check_observers(
        [
            r
            for tag in ("paired", "tcp", "loss", "prediction", "direct")
            if (p := folder / (tag + ".jsonl")).is_file()
            for r in read(p)
        ]
    )
    data = group(read(folder / "paired.jsonl"))
    data.update(group(read(folder / "tcp.jsonl"), tcp=True))
    out = {"main": data, "loss": loss_summary(read(folder / "loss.jsonl"))}
    for experiment in ("prediction", "direct"):
        path = folder / (experiment + ".jsonl")
        if path.is_file():
            extra = {}
            for row in read(path):
                if row["app"] not in ("echo", "nvim") or len(row["ms"]) != 32:
                    raise ValueError("wrong extra workload")
                if experiment == "prediction":
                    if row["via"] != "mosh" or row["prediction"] not in (
                        "adaptive",
                        "always",
                    ):
                        raise ValueError("wrong local prediction mode")
                elif (
                    row["via"] != "relay-v7"
                    or row.get("udp_meter")
                    or "quick_ack" in row
                    or "early_repairs" in row
                    or "preview" in row
                    or row.get("display") in ("predict", "fast")
                    or row["frames"] != row["verified"]
                ):
                    raise ValueError("wrong direct transport")
                key = row["app"] + "/" + row.get("prediction", "direct")
                if key in extra:
                    raise ValueError("duplicate extra trial")
                extra[key] = summarize([row])
                extra[key]["under_10ms"] = sum(v < 10 for v in row["ms"])
            if len(extra) != (4 if experiment == "prediction" else 2):
                raise ValueError("missing extra trials")
            out[experiment] = extra
    return out


if __name__ == "__main__":
    print(
        json.dumps(
            summary(Path(sys.argv[1] if len(sys.argv) > 1 else "results/compare")),
            indent=2,
            sort_keys=True,
        )
    )
