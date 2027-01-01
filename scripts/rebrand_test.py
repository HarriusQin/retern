"""Test ReTern's two installed commands, identity selection and live upgrades."""

import argparse
import os
import re
import subprocess as sp
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path

from session_test import PROGRAM, frame, line, stop


def check(client, daemon, legacy):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = Path(tmp)
        env = {"HOME": tmp, "PATH": os.defpath}

        def invoke(exe, *args, ok=True, **overrides):
            result = sp.run(
                [exe, *args],
                env={**env, **overrides},
                timeout=6,
                capture_output=True,
                check=False,
            )
            assert (result.returncode == 0) == ok, (args, result.stderr)
            return result.stdout.strip()

        for exe in (client, daemon):
            assert b"ReTern" in invoke(exe, "--version")
            assert exe.name.encode() in invoke(exe, "--help")
        assert b"ReTern" in invoke(client, "--help")
        invoke(daemon, "watch", "name", ok=False)
        pin = invoke(client, "identity")
        assert re.fullmatch(rb"[a-f0-9]{64}\.[a-f0-9]{64}", pin)
        assert pin == invoke(daemon, "identity")
        modern = root / ".retern"
        old = root / ".tern"
        assert (modern / "identity").is_file() and not old.exists()
        modern.rename(old)
        assert pin == invoke(client, "identity") and not modern.exists()
        other = root / "custom"
        second = invoke(client, "identity", RETERN_HOME=other, TERN_HOME=old)
        assert second != pin and second == invoke(client, "identity", TERN_HOME=other)
        invoke(client, "identity", RETERN_HOME="relative", ok=False)
        modern.symlink_to(old)
        invoke(client, "identity", ok=False)
        for key in ("RETERN_HOME", "TERN_HOME"):
            for suffix in ("", "/", "/."):
                invoke(client, "identity", ok=False, **{key: str(modern) + suffix})
            assert pin == invoke(client, "identity", **{key: str(old) + "/."})
        modern.unlink()
        other.rename(modern)
        assert second == invoke(client, "identity")
        assert pin == invoke(client, "identity", RETERN_HOME=old)
        modern.rename(other)
        old.chmod(0o755)
        invoke(client, "identity", ok=False)
        old.chmod(0o700)
        assert not modern.exists()

        def start(exe, *args, server=False):
            p = sp.Popen(
                [exe, *args],
                env={**env, "RETERN_HOME": str(other)} if server else env,
                stdin=sp.PIPE,
                stdout=sp.PIPE,
                bufsize=0,
            )
            stack.callback(stop, p)
            return p

        for pool in (False, True):
            name = f"retern-{os.getpid()}"
            slot = name + "-1" if pool else name
            suffix = "-pool" if pool else ""
            host = start(
                daemon,
                *(["pool"] if pool else []),
                "127.0.0.1:0",
                pin,
                *(["1"] if pool else []),
                "--ttl",
                "25",
                "--",
                sys.executable,
                "-u",
                "-c",
                PROGRAM,
                server=True,
            )
            ready, addr, remote_pin = line(host).split()
            assert ready == b"SERVING" and remote_pin == second
            initial = legacy or client
            relay = start(initial, "open" + suffix, name, addr, remote_pin)
            assert line(relay) == b"LISTENING\n"
            watcher = start(initial, "watch", slot)
            label = re.search(rb"READY-\d+:", frame(watcher, b"READY-"))[0]
            watcher.stdin.write(b"A")
            frame(watcher, label + b"A")
            assert b"state=" in invoke(client, "status", slot)
            stop(watcher)
            stop(relay)
            record = old / ("session-" + name)
            before = record.read_bytes()
            relay = start(client, "resume" + suffix, name)
            assert line(relay) == b"LISTENING\n"
            assert record.read_bytes() != before
            assert slot.encode() in invoke(client, "ls")
            invoke(client, "attach", slot, "--readonly", "--watch", ok=False)
            watcher = start(client, slot, "--watch")
            frame(watcher, label + b"A")
            watcher.stdin.write(b"B")
            frame(watcher, label + b"AB")
            watcher.stdin.write(b"q")
            for p in (watcher, relay, host):
                assert p.wait(timeout=12) == 0
            assert not record.exists() and not modern.exists()
        print("ReTern identity, daemon, single and pooled resume passed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--client", type=Path, default=Path("target/release/retern"))
    parser.add_argument("--daemon", type=Path, default=Path("target/release/reternd"))
    parser.add_argument("--legacy", type=Path)
    args = parser.parse_args()
    check(args.client, args.daemon, args.legacy)
