"""No key after the last echo. A v3 EOF must explicitly flush the delayed ACK."""

import subprocess as sp

exe = "./target/release/retern"
with sp.Popen(
    [exe, "host", "127.0.0.1:0", "--", "sh", "-c", "printf READY; sleep .25; printf x"],
    stdout=sp.PIPE,
) as server:
    try:
        client = sp.run(
            [exe, "probe"],
            input=server.stdout.readline(),
            capture_output=True,
            check=True,
            timeout=4,
        )
        assert b"524541445978" in client.stdout
        summary = server.communicate(timeout=3)[0]
        assert (
            server.returncode == 0
            and b"final=ok" in summary
            and b"flushes=1" in summary
        ), summary
        print("EOF flush after an idle compact echo OK")
    finally:
        if server.poll() is None:
            server.terminate()
