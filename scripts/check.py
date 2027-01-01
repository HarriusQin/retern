"""Run the lab server on this host and its client locally or over SSH."""

import argparse
import re
import shlex
import subprocess
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--bind", default="127.0.0.1")
parser.add_argument("--ssh", help="user@host of the client")
parser.add_argument("--dir", default=str(Path.cwd()))
parser.add_argument("--profile", choices=["clean", "loss", "burst"], default="clean")
parser.add_argument("--vim", action="store_true")
versions = parser.add_mutually_exclusive_group()
versions.add_argument("--v7", action="store_true", help="adaptive context checks")
versions.add_argument(
    "--v6", action="store_true", help="short-lived input references with context checks"
)
versions.add_argument(
    "--v5", action="store_true", help="experimental datagram templates"
)
versions.add_argument("--v4", action="store_true")
versions.add_argument("--v3", action="store_true")
args = parser.parse_args()
version = (
    7
    if args.v7
    else 6
    if args.v6
    else 5
    if args.v5
    else 4
    if args.v4
    else 3
    if args.v3
    else 2
)
exe = "./target/release/retern"
server = [
    exe,
    {2: "serve", 3: "host", 4: "host4", 5: "host5", 6: "host6", 7: "host7"}[version],
    args.bind + ":0",
]
client = [exe, "check", args.profile]
if args.vim:
    server.extend(["--", "vim", "-Nu", "NONE", "-i", "NONE", "-n", "-N"])
    client.append("vim")
if args.ssh:
    client = [
        "ssh",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        args.ssh,
        "cd " + shlex.quote(args.dir) + " && " + shlex.join(client),
    ]
with subprocess.Popen(server, stdout=subprocess.PIPE, text=True) as p:
    try:
        ticket = p.stdout.readline()
        if not ticket.startswith(f"TERN{version} "):
            raise RuntimeError("server did not issue ticket")
        result = subprocess.run(
            client,
            input=ticket,
            text=True,
            timeout=45,
            check=False,
            capture_output=True,
        )
        if result.returncode:
            raise RuntimeError(
                f"client exit {result.returncode}: {result.stderr[-500:]}"
            )
        summary = p.communicate(timeout=10)[0]
        print(result.stdout, end="")
        print(summary, end="")
        assert p.returncode == 0 and "verified=" in summary and "final=ok" in summary
        if args.v7 and args.profile != "clean" and not args.vim:
            assert int(re.search(r"repairs=(\d+)", summary)[1]) > 0, (
                "missing tail repair"
            )
    finally:
        if p.poll() is None:
            p.kill()
