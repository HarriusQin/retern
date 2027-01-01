"""Paired Linux to macOS cost and repetition experiments. Save only JSON counters."""

import argparse
import json
import subprocess
import sys
from pathlib import Path

APPS = ("echo", "scroll", "redraw", "clear", "nvim", "codex", "claude")
MODES = ("ssh", "relay-v4", "ssh-c", "relay")


def cases(phase):
    if phase == "claude":
        modes = ("ssh", "relay-v4", "relay-v5")
        for i in range(3):
            for mode in modes[i:] + modes[:i]:
                yield i + 1, "claude", mode, ["--cost"]
    elif phase == "v5":
        for i in range(2):
            for app in ("clear", "nvim", "claude", "scroll", "codex", "redraw", "echo"):
                for mode in (
                    ("relay-v4", "relay-v5") if not i else ("relay-v5", "relay-v4")
                ):
                    yield i + 1, app, mode, ["--cost"]
    elif phase == "audit":
        for app in APPS:
            yield 1, app, "relay-v4", ["--audit", "--counters"]
    elif phase == "idle":
        for mode in ("ssh", "relay-v4", "relay"):
            yield (
                1,
                "echo",
                mode,
                ["--cost", "--idle-s", "22", "--gap-ms", "300", "--samples", "12"],
            )
    else:
        for i in range(2):
            for app in APPS if phase == "bench" else ("echo",):
                modes = MODES if phase == "bench" else ("ssh", "relay-v4")
                for mode in modes if i == 0 else reversed(modes):
                    yield (
                        i + 1,
                        app,
                        mode,
                        ["--cost"] + (["--mux"] if phase == "mux" else []),
                    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host")
    parser.add_argument("ip")
    parser.add_argument("directory")
    parser.add_argument(
        "phase", choices=("bench", "mux", "idle", "audit", "v5", "claude")
    )
    parser.add_argument("--exe", default="target/release/retern")
    args = parser.parse_args()
    for i, app, mode, options in cases(args.phase):
        print(i, app, mode, file=sys.stderr, flush=True)
        cmd = [
            sys.executable,
            str(Path(__file__).with_name("bench.py")),
            args.host,
            args.ip,
            args.directory,
            "--exe",
            args.exe,
            "--via",
            mode,
            "--app",
            app,
            *options,
        ]
        data = json.loads(subprocess.check_output(cmd))
        if "frames" in data and data["frames"] != data["verified"]:
            raise ValueError("unverified frames")
        if args.phase == "audit" and "audit_frames" not in data:
            raise ValueError("server did not provide an audit")
        print(json.dumps({"round": i, **data}), flush=True)


if __name__ == "__main__":
    main()
