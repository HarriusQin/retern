"""Summarize numeric TERN_TRACE intervals. No PTY text or input is stored."""

import json
import re
import statistics
import sys
from pathlib import Path


def intervals(app, text):
    pairs = [
        (int(x), int(y)) for x, y in re.findall(r"pty_us=(\d+) submit_us=(\d+)", text)
    ]
    decode = list(map(int, re.findall(r"decode_us=(\d+)", text)))
    if not pairs or not decode:
        raise ValueError(f"{app} needs both server and client TERN_TRACE records")
    post = [b - a for a, b in pairs]
    if min(post) < 0:
        raise ValueError("inconsistent timestamps")
    return {
        "app": app,
        "pty_us": [a for a, b in pairs],
        "submit_us": [b for a, b in pairs],
        "post_pty_us": post,
        "decode_us": decode,
    }


def main():
    if len(sys.argv) < 2:
        raise SystemExit("usage: frame_timing.py APP.trace [APP.trace ...]")
    data = []
    for name in sys.argv[1:]:
        path = Path(name)
        row = intervals(path.stem.rsplit("-", 1)[-1], path.read_text())
        data.append(row)
        print(
            row["app"],
            "server samples",
            len(row["post_pty_us"]),
            "post-PTY median (us)",
            statistics.median(row["post_pty_us"]),
            file=sys.stderr,
        )
    print(json.dumps(data))


if __name__ == "__main__":
    main()
