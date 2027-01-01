"""Black-box native v3 experiments on the two owned test hosts."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
APPS = ["echo", "paste", "nvim", "scroll", "codex", "claude", "clear"]


def edit(path, marker, replacement):
    text = path.read_text()
    if text.count(marker) != 1:
        raise ValueError(f"changed harness {path.name} at {marker}")
    path.write_text(text.replace(marker, replacement))


def prepare(tmp):
    d = Path(tmp) / "scripts"
    shutil.copytree(ROOT / "scripts", d, ignore=shutil.ignore_patterns("__pycache__"))
    with (HERE.parent / "economics/meter.patch").open() as stream:
        subprocess.run(["patch", "-s", "-p1"], stdin=stream, cwd=tmp, check=True)
    edit(
        d / "bench.py",
        '            if args.via == "relay-session1":',
        """            if os.environ.get("TEST_COST_SERVER") == "1":
                command += "export TERN_SESSION_V3=1\\n"
            if os.environ.get("TERN_NO_INLINE") == "1":
                command += "export TERN_NO_INLINE=1\\n"
            if args.via == "relay-session1":""",
    )
    edit(
        d / "bench.py",
        "            start = time.monotonic()\n            send(sink, ch.encode())",
        """            if meter:
                stats.setdefault("event_offsets", []).append(meter.snapshot()["count"] - before["count"])
            start = time.monotonic()
            send(sink, ch.encode())""",
    )
    edit(
        d / "session_test.py",
        "                    setup + command,",
        """                    setup + "export TERN_SESSION_V3=1 TERN_SESSION_STATS=1; " + command,""",
    )
    edit(
        d / "session_test.py",
        "        print(json.dumps(metrics), flush=True)",
        """        trace = server.stdout.read().decode().split()
        assert "cost_v3=1" in trace and "final=ok" in trace
        metrics.update(cost_v3=1, final="ok")
        print(json.dumps(metrics), flush=True)""",
    )
    shutil.copyfile(HERE.parent / "echo/masks.py", d / "masks.py")
    edit(d / "masks.py", "tern-echo-lab", "retern")
    edit(
        d / "masks.py",
        "export TERN_SESSION_STATS=1;",
        "export TERN_SESSION_STATS=1 TERN_SESSION_V3=1;",
    )
    edit(
        d / "masks.py",
        '"uppercase": True,',
        '"cost_v3": int(info["cost_v3"]), "uppercase": True,',
    )
    return d


def order(suite):
    if suite == "checks":
        yield "masks", "v3", ["masks.py"]
        for app in ["echo", "nvim", "codex", "claude"]:
            extra = [] if app == "echo" else ["--" + app]
            yield "cut." + app, "v3", ["session_test.py", "--cut", *extra]
        return
    if suite == "draft":
        modes = ["v2", "v3", "separate"]
        for i in range(3):
            for mode in modes[i:] + modes[:i]:
                yield f"claude.{i + 1}.{mode}", mode, ["claude", 16, 80, None]
    elif suite == "confirm":
        for app in APPS:
            yield f"{app}.v3", "v3", [app, 16, 80, None]
        yield "claude.v2", "v2", ["claude", 16, 80, None]
    elif suite in ("main", "tuned"):
        for i in range(3):
            for j, app in enumerate(APPS):
                modes = ["v2", "v3", "ssh"]
                start = (i + j + int(suite == "tuned")) % 3
                for mode in modes[start:] + modes[:start]:
                    yield f"{app}.{i + 1}.{mode}", mode, [app, 16, 80, None]
    elif suite == "ab":
        for i in range(2):
            for app in ("paste", "nvim", "scroll", "clear"):
                for mode in ["v3", "separate"] if not i else ["separate", "v3"]:
                    yield f"{app}.{i + 1}.{mode}", mode, [app, 32, 80, None]
    elif suite == "loss":
        for app in ("echo", "paste", "nvim"):
            for mode in ("v2", "v3", "separate"):
                yield f"{app}.{mode}", mode, [app, 16, 160, 9]
    elif suite == "long":
        for app in ("echo", "scroll", "claude", "codex"):
            for mode in ("v2", "v3"):
                yield f"{app}.{mode}", mode, [app, 48, 80, None]
    else:
        for mode in ("v3", "server", "client"):
            yield f"compat.{mode}", mode, ["echo", 16, 80, None]
        for app in ("paste", "nvim", "clear"):
            yield f"{app}.v3", "v3", [app, 16, 80, None]


def run(p, directory, case, mode, args):
    env = dict(
        os.environ,
        TERN_SESSION_V1="0",
        TERN_SESSION_V3=str(int(mode in ("v3", "client", "separate"))),
        TEST_COST_SERVER=str(int(mode in ("v3", "server", "separate"))),
        TERN_NO_INLINE=str(int(mode == "separate")),
    )
    env.pop("TERN_TEST_CLIENT", None)
    if p.suite == "checks":
        name, *opts = args
    else:
        app, n, period, drop = args
        name = "bench.py"
        opts = [
            "--cost",
            "--via",
            "ssh" if mode == "ssh" else "relay-session",
            "--app",
            app,
            "--samples",
            str(n),
            "--period-ms",
            str(period),
        ]
        if drop:
            opts += ["--drop-at", str(drop), "--drop-min-bytes", "30"]
    print(case, file=sys.stderr, flush=True)
    data = json.loads(
        subprocess.check_output(
            [sys.executable, str(directory / name), p.host, p.ip, p.remote, *opts],
            env=env,
            cwd=ROOT,
            timeout=90,
        )
    )
    if p.suite == "checks" and data.get("cost_v3") != 1:
        raise ValueError("check did not run v3")
    if p.suite != "checks" and (
        data.get("cost_v3", 0) != int(mode in ("v3", "separate"))
        or len(data["ms"]) != n
    ):
        raise ValueError("negotiated protocol or event count mismatch")
    print(json.dumps(dict(case=case, mode=mode, **data)), flush=True)


def main():
    parser = argparse.ArgumentParser()
    for name in ("host", "ip", "remote"):
        parser.add_argument(name)
    parser.add_argument(
        "--suite",
        choices=[
            "main",
            "ab",
            "loss",
            "long",
            "checks",
            "pilot",
            "confirm",
            "tuned",
            "draft",
        ],
        required=True,
    )
    parser.add_argument("--skip", type=int, default=0)
    parser.add_argument("--until", type=int, default=1000)
    p = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="policy-", dir=ROOT / "target") as tmp:
        d = prepare(tmp)
        for i, (case, mode, args) in enumerate(order(p.suite), 1):
            if p.skip < i <= p.until:
                run(p, d, case, mode, args)


if __name__ == "__main__":
    main()
