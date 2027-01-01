"""Slow transport regressions. Run after cargo build --release."""

import subprocess as sp
import sys
import time

exe = "./target/release/retern"
case = sys.argv[1]
if case == "eof":
    with sp.Popen(
        [exe, "raw", "sh", "-c", "stty raw -echo; printf READY; sleep 3"],
        stdin=sp.PIPE,
        stdout=sp.PIPE,
    ) as p:
        assert p.stdout.read(5) == b"READY"
        p.stdin.close()
        try:
            assert p.wait(timeout=1) != 0
        finally:
            if p.poll() is None:
                p.terminate()
else:
    cmd = {
        "idle": "sleep 33; printf done",
        "hold": "sleep .25; printf text; sleep .06; printf '\\033[?2026h'; sleep .88; printf '\\033[?2026l'; sleep .15",
    }[case]
    with sp.Popen(
        [exe, "serve", "127.0.0.1:0", "--", "sh", "-c", cmd], stdout=sp.PIPE
    ) as p:
        ticket = p.stdout.readline()
        client = sp.Popen(
            [exe, "probe", "clean" if case == "idle" else "loss"],
            stdin=sp.PIPE,
            stdout=sp.PIPE,
        )
        try:
            start = time.monotonic()
            client.stdin.write(ticket)
            client.stdin.flush()
            if case == "hold":
                for line in client.stdout:
                    if b"74657874" in line:
                        assert time.monotonic() - start < 0.95, (
                            "repair waited for hold release"
                        )
                        break
                else:
                    raise AssertionError("missing screen")
            data = client.communicate(timeout=40)[0]
            assert client.returncode == 0
            if case == "hold":
                assert b"repairs=1" in p.stdout.read()

            assert p.wait(timeout=5) == 0
        finally:
            for process in [client, p]:
                if process.poll() is None:
                    process.kill()
                    process.wait()
print(case, "ok")
