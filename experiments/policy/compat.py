"""Run legacy v1 and both directions against a preserved pre-v3 executable."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from collect import ROOT, edit


def main():
    host, ip, remote = sys.argv[1:]
    env = dict(os.environ, TERN_SESSION_V1="0", TERN_SESSION_V3="1")
    env.pop("TERN_TEST_CLIENT", None)

    def run(path, args, case):
        result = json.loads(
            subprocess.check_output(
                [sys.executable, str(path), host, ip, remote, *args],
                cwd=ROOT,
                env=env,
                timeout=70,
            )
        )
        print(json.dumps(dict(case=case, **result)), flush=True)

    run(
        ROOT / "scripts/bench.py",
        [
            "--via",
            "relay-session1",
            "--app",
            "echo",
            "--samples",
            "3",
            "--period-ms",
            "80",
            "--counters",
        ],
        "v1",
    )
    old = "target/policy/tern-v2"
    for peer in ("client", "server"):
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
            path = Path(tmp) / "session_test.py"
            for name in (path.name, "drafts.py"):
                shutil.copyfile(ROOT / "scripts" / name, Path(tmp) / name)
            if peer == "server":
                edit(path, 'directory + "/" + EXE,', f'directory + "/{old}",')
                env.pop("TERN_TEST_CLIENT", None)
            else:
                env["TERN_TEST_CLIENT"] = old
            edit(
                path,
                "                    setup + command,",
                '                    setup + "export TERN_SESSION_STATS=1 TERN_SESSION_V3=1; " + command,',
            )
            edit(
                path,
                "        print(json.dumps(metrics), flush=True)",
                """        trace = server.stdout.read().decode().split()
        assert "final=ok" in trace and "cost_v3=1" not in trace
        metrics.update(final="ok", fallback="v2")
        print(json.dumps(metrics), flush=True)""",
            )
            run(path, [], "old_" + peer)


if __name__ == "__main__":
    main()
