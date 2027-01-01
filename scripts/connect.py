"""Start a single ReTern PTY over authenticated SSH. Keep the ticket off the terminal."""

import argparse
import shlex
import subprocess as sp
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument(
    "--relay", metavar="NAME", help="keep one local session alive for retern join NAME"
)
preview = parser.add_mutually_exclusive_group()
preview.add_argument(
    "--predict-fast",
    action="store_true",
    help="preview after one verified letter in a non-sensitive session (may expose hidden input sooner)",
)
preview.add_argument(
    "--predict",
    action="store_true",
    help="preview likely local echo in non-sensitive sessions only (may reveal hidden input)",
)
parser.add_argument(
    "--early-repair",
    action="store_true",
    help="v7 experimental single-datagram deadline",
)
parser.add_argument(
    "--quick-ack",
    action="store_true",
    help="v7 request 15 ms maximum QUIC ACK delay (may increase traffic)",
)
versions = parser.add_mutually_exclusive_group()
versions.add_argument("--v7", action="store_true", help="adaptive context checks")
versions.add_argument(
    "--v6", action="store_true", help="short-lived input references with context checks"
)
versions.add_argument(
    "--v5", action="store_true", help="experimental datagram templates"
)
versions.add_argument("--v4", action="store_true", help="use the conditional codec")
versions.add_argument("--v2", action="store_true", help="use a v2-only server")
parser.add_argument("host", help="SSH user@host")
parser.add_argument("ip", help="specific remote bind address reachable over UDP")
parser.add_argument("directory", help="remote absolute ReTern directory")
parser.add_argument("command", nargs=argparse.REMAINDER)
a = parser.parse_args()
if (a.early_repair or a.quick_ack) and not a.v7:
    parser.error("--early-repair and --quick-ack require --v7")
flags = ["--predict-fast"] if a.predict_fast else ["--predict"] if a.predict else []
if flags and a.relay:
    parser.error(
        f"enable prediction on the local frontend with retern join NAME {flags[0]}"
    )
version = 7 if a.v7 else 6 if a.v6 else 5 if a.v5 else 4 if a.v4 else 2 if a.v2 else 3
if not a.command:
    parser.error("provide a remote command")
exe = "target/release/retern"
client = Path(__file__).resolve().parent.parent / exe
addr = "[" + a.ip + "]" if ":" in a.ip else a.ip
command = 'export PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"; exec ' + shlex.join(
    [
        *(["env"] if a.quick_ack or a.early_repair else []),
        *(["TERN_EARLY_REPAIR=1"] if a.early_repair else []),
        *(["TERN_QUICK_ACK=1"] if a.quick_ack else []),
        a.directory + "/" + exe,
        {2: "serve", 3: "host", 4: "host4", 5: "host5", 6: "host6", 7: "host7"}[
            version
        ],
        addr + ":0",
        "--",
        *a.command,
    ]
)
with sp.Popen(
    [
        "ssh",
        "-nT",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "BatchMode=yes",
        "--",
        a.host,
        command,
    ],
    stdout=sp.PIPE,
) as server:
    try:
        ticket = server.stdout.readline()
        if not ticket.startswith(f"TERN{version} ".encode()):
            raise SystemExit("missing ticket from SSH")
        sp.run(
            [client, "relay", a.relay] if a.relay else [client, "attach", *flags],
            input=ticket,
            check=True,
        )
        if server.wait(timeout=10) != 0:
            raise SystemExit("server exited with an error")
    finally:
        if server.poll() is None:
            server.terminate()
