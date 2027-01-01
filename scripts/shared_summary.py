"""Recompute measured costs of v6 (no terminal data or connections needed)."""

import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

from cost_summary import summarize
from shared_matrix import cases


def summarize_group(rows):
    v = summarize(rows)
    v["bytes_per_input"] = rows[0]["input_bytes_per_sample"]
    if "template_attempts" in rows[0]:
        attempts = sum(x["template_attempts"] for x in rows)
        v["selector_us"] = (
            round(sum(x["template_ns"] for x in rows) / 1000 / attempts, 3)
            if attempts
            else None
        )
        # cost_summary uses v5 terminology for a single extra layer.
        v["before_templates"] = v.pop("same_frame_v4")
        v.pop("us_attempt")
    if "shared_hits" in rows[0]:
        for name in (
            "shared_hits",
            "shared_saved",
            "guard_bytes",
            "checkpoint_bytes",
            "paused",
            "guard_rejects",
            "context_resets",
        ):
            v[name] = round(statistics.mean(x[name] for x in rows), 3)
        v["before_templates"] -= v["checkpoint_bytes"]
    return v


def read(folder):
    expected = set(cases())
    groups = defaultdict(list)
    for x in map(json.loads, (folder / "paired.jsonl").read_text().splitlines()):
        expected.remove((x["round"], x["app"], x["via"]))
        if (
            len(x["ms"]) != 32
            or x.get("frames") != x.get("verified")
            or x.get("context_resets")
        ):
            raise ValueError("incomplete or recovered main sample")
        groups[x["app"] + "/" + x["via"]].append(x)
    if expected:
        raise ValueError(f"missing samples {expected}")
    result = {k: summarize_group(v) for k, v in groups.items()}
    extra = list(map(json.loads, (folder / "optimized.jsonl").read_text().splitlines()))
    if len(extra) != 2 or not all(
        x["app"] == "paste"
        and x["shared_hits"] == 32
        and x["verified"] == x["frames"]
        and x["context_resets"] == 0
        for x in extra
    ):
        raise ValueError("incomplete post-optimization verification")
    result["paste/optimized"] = summarize_group(extra)
    return result


if __name__ == "__main__":
    print(
        json.dumps(
            read(Path(sys.argv[1] if len(sys.argv) > 1 else "results/shared")), indent=2
        )
    )
