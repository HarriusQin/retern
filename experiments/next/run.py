"""Measure native v4, its controls and SSH using the same scratch PTYs."""

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "policy"))
from collect import APPS, ROOT, edit, prepare


def setup(tmp):
    d = prepare(tmp)
    b = d / "bench.py"
    marker = '            if os.environ.get("TEST_COST_SERVER") == "1":'
    edit(
        b,
        marker,
        """            for flag in ("TERN_NO_PACING", "TERN_TIMELINE"):
                if os.environ.get(flag) == "1":
                    command += f"export {flag}=1\\n"
            if os.environ.get("TEST_TEMPORAL") == "1":
                command += "export TERN_SESSION_V4=1\\n"
"""
        + marker,
    )
    edit(
        b,
        '            stats["mac"] = cost.parse_time(timing.read().decode(errors="replace"))',
        """            captured = timing.read().decode(errors="replace")
            stats["mac"] = cost.parse_time(captured)
            if os.environ.get("TERN_TIMELINE") == "1":
                stats["timeline"] = [v for v in captured.splitlines() if v.startswith("TN ")]""",
    )
    edit(
        b,
        "}[app]",
        """}[app]
if os.environ.get("TEST_FIXTURE") in ("cycle","burst","recover"):
    program = shlex.join(["python3","-u",args.directory + "/experiments/next/fixture.py", os.environ["TEST_FIXTURE"]])""",
    )
    for f in ("masks.py", "session_test.py"):
        edit(
            d / f,
            "export TERN_SESSION_STATS=1 TERN_SESSION_V3=1;"
            if f == "masks.py"
            else "export TERN_SESSION_V3=1 TERN_SESSION_STATS=1;",
            "export TERN_SESSION_V4=1 TERN_SESSION_STATS=1;",
        )
    edit(
        d / "session_test.py",
        '"cost_v3=1" in trace',
        '"temporal_v4=1" in trace and "cost_v3=1" in trace',
    )
    edit(
        d / "masks.py",
        '"cost_v3": int(info["cost_v3"])',
        '"temporal_v4": int(info["temporal_v4"])',
    )
    edit(
        d / "session_test.py",
        "metrics.update(cost_v3=1,",
        "metrics.update(temporal_v4=1,",
    )
    return d


def cases(suite):
    if suite == "checks":
        yield "masks", "v4"
        for a in ("echo", "nvim", "codex", "claude"):
            yield a, "v4"
    elif suite == "main":
        for i in range(3):
            for j, a in enumerate(APPS):
                modes = ["v3", "v4", "ssh"]
                k = (i + j) % 3
                for mode in modes[k:] + modes[:k]:
                    yield a, mode
    elif suite == "trace":
        for a in ("echo", "burst", "claude", "codex", "nvim"):
            for mode in ("off", "v4"):
                yield a, mode
    elif suite == "compat":
        for mode in ("client", "server", "v2", "v4"):
            yield "echo", mode
    elif suite == "loss":
        for a in ("echo", "nvim", "paste"):
            for mode in ("v3", "v4"):
                yield a, mode
    elif suite == "final":
        for j, app in enumerate(APPS):
            for mode in ("v4", "ssh") if j % 2 == 0 else ("ssh", "v4"):
                yield app, mode
    elif suite == "cooldown":
        for a in ("recover", "nvim", "claude", "codex", "burst"):
            for mode in (
                ("tail", "v4", "v4", "tail") if a in ("nvim", "recover") else ("v4",)
            ):
                yield a, mode
    elif suite == "tuned":
        for a in ("burst", "nvim", "claude", "codex"):
            for mode in ("pilot", "v4", "v4", "pilot"):
                yield a, mode
    elif suite == "cycles":
        for a in ("burst", "cycle"):
            for mode in ("v3", "off", "v4", "v4", "off", "v3"):
                yield a, mode


def main():
    p = argparse.ArgumentParser()
    for name in ("host", "ip", "remote"):
        p.add_argument(name)
    p.add_argument(
        "--suite",
        choices=[
            "main",
            "checks",
            "loss",
            "trace",
            "cycles",
            "compat",
            "tuned",
            "cooldown",
            "final",
        ],
        required=True,
    )
    p.add_argument(
        "--historical",
        action="store_true",
        help="use the archived publication controls for the original measurement phases",
    )
    p.add_argument("--skip", type=int, default=0)
    p.add_argument("--until", type=int, default=1000)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
        d = setup(tmp)
        for index, (app, mode) in enumerate(cases(args.suite), 1):
            if not args.skip < index <= args.until:
                continue
            case = f"{app}.{index}.{mode}"
            print(case, file=sys.stderr, flush=True)
            v4 = mode in ("v4", "off", "pilot", "tail")
            fixture = app in ("burst", "cycle", "recover")
            trace = args.suite == "trace"
            env = dict(
                os.environ,
                TERN_SESSION_V1="0",
                TERN_SESSION_V3=str(int(mode != "v2")),
                TEST_COST_SERVER=str(int(mode != "v2")),
                TERN_NO_INLINE="0",
                TERN_SESSION_V4=str(int(v4 or mode == "client")),
                TEST_TEMPORAL=str(int(v4 or mode == "server")),
                TERN_TIMELINE=str(int(trace)),
                TERN_NO_PACING=str(int(mode == "off")),
                TEST_FIXTURE=app if fixture else "",
            )
            env.pop("TERN_TEST_CLIENT", None)
            n = 1 if app == "cycle" else 8 if trace else 16
            if args.suite == "checks":
                script = "masks.py" if app == "masks" else "session_test.py"
                opts = (
                    []
                    if app == "masks"
                    else ["--cut"] + ([] if app == "echo" else ["--" + app])
                )
            else:
                script = "bench.py"
                opts = [
                    "--cost",
                    "--via",
                    "ssh" if mode == "ssh" else "relay-session",
                    "--app",
                    "echo" if fixture else app,
                    "--samples",
                    str(n),
                    "--period-ms",
                    "160" if args.suite == "loss" else "80",
                ]
                if mode == "v3" and (ROOT / "target/next/tern-before").is_file():
                    opts += ["--exe", "target/next/tern-before"]
                if args.historical and v4 and args.suite in ("main", "cycles", "trace"):
                    opts += ["--exe", "target/next/tern-pilot"]
                if args.historical and mode == "v4" and args.suite == "tuned":
                    opts += ["--exe", "target/next/tern-tail"]
                if mode == "tail":
                    opts += ["--exe", "target/next/tern-tail"]
                if mode == "pilot":
                    opts += ["--exe", "target/next/tern-pilot"]
                if args.suite == "loss":
                    opts += ["--drop-at", "9", "--drop-min-bytes", "30"]
            data = json.loads(
                subprocess.check_output(
                    [
                        sys.executable,
                        str(d / script),
                        args.host,
                        args.ip,
                        args.remote,
                        *opts,
                    ],
                    env=env,
                    cwd=ROOT,
                    timeout=100,
                )
            )
            if data.get("temporal_v4", 0) != int(v4):
                raise ValueError(("unexpected ALPN", case, data.get("cost_v3")))
            if args.suite != "checks" and (
                len(data["ms"]) != n
                or data.get("cost_v3", 0) != int(mode not in ("v2", "ssh"))
            ):
                raise ValueError("bad event count or negotiation")
            if trace:
                from oracle import summary

                summary(data["timeline"])
            print(
                json.dumps(dict(case=case, mode=mode, workload=app, **data)), flush=True
            )


if __name__ == "__main__":
    main()
