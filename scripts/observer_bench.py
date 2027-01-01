"""Replay deterministic TTY paints and compare the complete observer responses."""

import argparse
import io
import json
import statistics
import subprocess as sp
import time


def measure(binary, buffered, width):
    with sp.Popen([binary, "observe"], stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0) as p:
        out = io.BufferedReader(p.stdout) if buffered else p.stdout
        content = b"".join(f"\x1b[{i};1H".encode() + b"x" * width for i in range(1, 24))
        p.stdin.write(content)
        assert out.readline().startswith(b"FRAME 1 ")
        samples = []
        replies = []
        for i in range(144):
            frame = f"\x1b[24;1H\x1b[4m{chr(65 + i % 26)}\x1b[0m".encode()
            start = time.monotonic_ns()
            p.stdin.write(frame)
            result = out.readline()
            elapsed = time.monotonic_ns() - start
            assert result.startswith(f"FRAME {i + 2} ".encode())
            replies.append(result)
            if i >= 16:
                samples.append(round(elapsed / 1000, 2))
        p.stdin.close()
        if p.wait(timeout=4):
            raise RuntimeError("observer failed")
        return replies, samples


def run(args):
    for width in (0, 40, 88):
        reference = None
        for mode, binary, buffered in (
            ("previous", args.before, False),
            ("buffered", args.before, True),
            ("current", args.after, True),
        ):
            replies, values = measure(binary, buffered, width)
            if reference is None:
                reference = replies
            if reference != replies:
                raise RuntimeError("observer output changed")
            print(
                json.dumps(
                    {
                        "mode": mode,
                        "width": width,
                        "frame_B": len(replies[-1]),
                        "us": values,
                        "median_us": round(statistics.median(values), 2),
                        "p95_us": sorted(values)[(95 * len(values) - 1) // 100],
                    }
                )
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("before", help="path to the pre-optimization ReTern executable")
    parser.add_argument("after", nargs="?", default="target/release/retern")
    run(parser.parse_args())
