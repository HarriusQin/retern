"""Controlled remote PTY redraws. The final row is the acknowledgement."""

import os
import random
import string
import sys
import time
import tty

rng = random.Random(31011)
phases = [
    b"\x1b[3;1H"
    + "".join(rng.choices(string.ascii_letters, k=58)).encode()
    + b"\x1b[1;1H"
    for _ in range(12)
]
tty.setraw(0)
os.write(1, b"READY")
line = b""
cycle = sys.argv[1] == "cycle"
while True:
    ch = os.read(0, 1)
    if ch in (b"", b"\x04"):
        break
    line += ch
    if sys.argv[1] == "recover":
        # One split redraw, followed by short non-echo updates.
        if len(line) == 1:
            os.write(1, phases[0])
            time.sleep(0.004)
        os.write(1, b"\x1b[2;1H" + ch + b"\x1b[1;1HREADY" + line + b"\x1b[1;1H")
        continue
    for i in range(48 if cycle else 18):
        os.write(1, phases[i % len(phases)])
        time.sleep(0.110 if cycle else 0.001)
    os.write(1, b"\x1b[1;1HREADY" + line + b"\x1b[1;1H")
