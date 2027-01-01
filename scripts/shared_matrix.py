"""Run an ordered v5/v6 comparison. Keep real CLI prompts unsubmitted."""

import json
import subprocess
import sys
from pathlib import Path

APPS = ("paste", "nvim", "clear", "echo", "scroll", "codex", "claude", "redraw")


def cases():
    for i in range(2):
        for app in APPS:
            modes = ["relay-v5", "relay-v6"]
            if app == "paste":
                modes += ["ssh", "ssh-c"]
            for mode in modes if i == 0 else reversed(modes):
                yield i + 1, app, mode


def run(entries):
    if len(sys.argv) != 4:
        raise SystemExit(f"{Path(sys.argv[0]).name} HOST IP REMOTE")
    for i, app, mode in entries:
        print(i, app, mode, file=sys.stderr, flush=True)
        cmd = [
            sys.executable,
            str(Path(__file__).with_name("bench.py")),
            *sys.argv[1:],
            "--app",
            app,
            "--via",
            mode,
            "--cost",
        ]
        data = json.loads(subprocess.check_output(cmd))
        if data.get("verified") != data.get("frames") or len(data["ms"]) != 32:
            raise RuntimeError("incomplete transcript")
        if data.get("context_resets"):
            raise RuntimeError("unexpected recovery")
        print(json.dumps({"round": i, **data}), flush=True)


if __name__ == "__main__":
    run(cases())
