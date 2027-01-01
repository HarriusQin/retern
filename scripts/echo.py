"""Interactive controlled workload for both SSH and the ReTern PTY."""

import random
import string
import sys
import tty

if "scroll" in sys.argv:
    rng = random.Random(4279)
    content = [
        "".join(rng.choices(string.ascii_letters + string.digits, k=88))
        for _ in range(100)
    ]
tty.setraw(0)
print("READY", end="", flush=True)
line = ""
while True:
    ch = sys.stdin.read(1)
    if ch in ("", "\x04"):
        break
    if "paste" in sys.argv:
        block = ch + sys.stdin.read(47)
        if len(block) != 48:
            raise ValueError("incomplete paste")
        print("\x1b[1;1H" + block, end="", flush=True)
        continue
    line += ch
    if "scroll" in sys.argv:
        print(
            "\x1b[H"
            + "".join(f"\x1b[{i};1H" + content[len(line) + i] for i in range(2, 24))
            + "\x1b[1;1H"
            + line,
            end="",
            flush=True,
        )
    elif "clear" in sys.argv:
        # Alternate between an application panel and the cleared region.
        payload = "abcdefgh" * 11 if len(line) % 2 else "\x1b[2K"
        print(
            "".join(f"\x1b[{i};1H" + payload for i in range(2, 24))
            + "\x1b[1;1H"
            + line,
            end="",
            flush=True,
        )
    elif "redraw" in sys.argv:
        print(
            "\x1b[H"
            + "".join(f"\x1b[{i};1H" + ("abcdefgh" * 11) for i in range(2, 24))
            + "\x1b[1;1H"
            + line,
            end="",
            flush=True,
        )
    else:
        print(ch, end="", flush=True)
