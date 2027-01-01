"""Compare the terminal's reconstructed result, independent of ANSI paint grouping."""

import subprocess as sp


def final_screen(data):
    # Both smoke tests finish at 110x30. Replay up to the alternate screen exit.
    content, done, _ = data.rpartition(b"\x1b[?1049l")
    assert done, "alternate screen was not restored"
    lines = sp.check_output(
        ["target/release/retern", "observe", "110", "30"], input=content, timeout=4
    ).splitlines()
    frames = [line for line in lines if line.startswith(b"FRAME ")]
    assert frames, "no observable frame"
    return bytes.fromhex(frames[-1].split(b" ", 2)[2].decode()).decode()
