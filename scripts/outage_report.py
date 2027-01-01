"""Check an outage run and print its measured per-path cost and recovery time."""

import json
import sys
from pathlib import Path

DEFAULT = Path(__file__).resolve().parents[1] / "results" / "outage"


def read(root, name):
    lines = (root / (name + ".jsonl")).read_text().splitlines()
    return [json.loads(line) for line in lines]


def require(row, *keys):
    for key in keys:
        if row.get(key) is not True:
            raise ValueError(f"missing or false {key}: {row}")


def main(root):
    def case(name):
        (row,) = read(root, "final-" + name)
        return row

    def resumed(name):
        row = case(name)
        require(
            row, "early_write_verified", "rotated", "ordered", "same_pty", "new_port"
        )
        return row

    baseline = json.loads((root / "baseline.json").read_text())
    if not 300 <= baseline["relay_exited_s"] < baseline["target_s"] == 360:
        raise ValueError(baseline)
    print("client slots cut_s restored_ms offline_up_B avg_B/s")
    for platform, os_name in (("linux", "linux"), ("mac", "darwin")):
        for slots, suffix in ((1, ""), (2, "-pool")):
            row = resumed(platform + suffix)
            require(row, "observed_retry")
            if (
                row["client"] != os_name
                or row["slots"] != slots
                or row["cut_s"] < 360
                or row["paused"]
                or row["migrate"]
                or row["offline_up_B"] <= 0
                or row["restored_ms"] <= 0
            ):
                raise ValueError(row)
            print(
                os_name,
                slots,
                row["cut_s"],
                row["restored_ms"],
                row["offline_up_B"],
                round(row["offline_up_B"] / row["cut_s"], 1),
            )
        require(resumed(platform + "-suspend"), "paused")
        require(resumed(platform + "-migrate"), "migrate", "observed_retry")
    for name in ("mac-expiry", "pool-expiry"):
        require(case(name), "expired")
    for name in ("from-legacy", "to-legacy"):
        resumed(name)
    require(case("eof"), "recovered_final_screen", "independent_close")
    require(case("lost-welcome"), "lost_welcome_recovered", "stale_denied")
    (handoff,) = read(root, "standalone")
    require(
        handoff,
        "standalone",
        "before_commit",
        "after_commit",
        "old_denied",
        "same_process",
    )
    checks = read(root, "checks")
    expected = ["claude", "codex", "echo", "masks", "nvim"]
    if sorted(row["workload"] for row in checks) != expected:
        raise ValueError(checks)
    for row in checks:
        if row["final"] != "ok":
            raise ValueError(row)
        if row["workload"] == "masks":
            require(row, "masked", "uppercase")
        else:
            require(row, "rotated_after_cut")
    print("Outage and compatibility checks passed.")


if __name__ == "__main__":
    main(Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT)
