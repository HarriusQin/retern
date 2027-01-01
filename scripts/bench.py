"""Black-box screen echo benchmark. Never submit text to an AI service."""

import argparse
import io
import json
import os
import queue
import re
import shlex
import statistics
import subprocess as sp
import tempfile
import threading
import time
from contextlib import ExitStack
from pathlib import Path

import cost
import drafts
import peer

parser = argparse.ArgumentParser()
parser.add_argument("host")
parser.add_argument("ip")
parser.add_argument("directory")
parser.add_argument(
    "--app",
    choices=["nvim", "claude", "codex", "echo", "redraw", "scroll", "clear", "paste"],
    required=True,
)
parser.add_argument(
    "--via",
    choices=[
        "ssh",
        "ssh-c",
        "mosh",
        "et",
        "retern",
        "tern",
        "relay",
        "relay-v2",
        "v3",
        "relay-v4",
        "v4",
        "relay-v7",
        "relay-session",
        "relay-session1",
        "v7",
        "relay-v6",
        "v6",
        "relay-v5",
        "v5",
    ],
    required=True,
)
parser.add_argument("--exe", default="target/release/retern")
parser.add_argument("--samples", type=int, default=32)
parser.add_argument(
    "--inspect", action="store_true", help="show a short sample of the observed screen"
)
parser.add_argument(
    "--counters", action="store_true", help="steady-state Linux ss or relay counters"
)
parser.add_argument("--gap-ms", type=int, default=25)
parser.add_argument(
    "--pause-every",
    type=int,
    default=0,
    help="pause 1.2 seconds after each group of N samples to test idle re-entry",
)
parser.add_argument(
    "--quick-ack",
    action="store_true",
    help="request shorter QUIC acknowledgements from the v7 client",
)
parser.add_argument(
    "--early-repair",
    action="store_true",
    help="v7 experimental single-datagram deadline",
)
parser.add_argument(
    "--display",
    choices=("confirmed", "predict", "fast"),
    help="measure first visible text via a real ReTern join PTY",
)
parser.add_argument(
    "--period-ms",
    type=int,
    default=0,
    help="target interval between writes, including wait for visible text",
)
parser.add_argument(
    "--cost",
    action="store_true",
    help="measure phase bytes, Linux processes and macOS command usage",
)
parser.add_argument("--idle-s", type=float, default=0)
parser.add_argument(
    "--mux", action="store_true", help="use an isolated, preconnected OpenSSH master"
)
parser.add_argument(
    "--audit",
    action="store_true",
    help="enable aggregate screen and encoding diagnostics",
)
parser.add_argument("--mosh-server", default="mosh-server")
parser.add_argument("--mosh-client", default="mosh-client")
parser.add_argument(
    "--prediction", choices=("never", "adaptive", "always"), default="never"
)
parser.add_argument(
    "--meter",
    action="store_true",
    help="use the same local UDP counter for Mosh and ReTern",
)
parser.add_argument(
    "--drop-at",
    type=int,
    help="discard first return datagram after this input (1-based)",
)
parser.add_argument(
    "--drop-min-bytes",
    type=int,
    default=0,
    help="wait for an eligible return UDP length after --drop-at",
)
parser.add_argument("--et-server", default="etserver")
parser.add_argument("--et-terminal", default="etterminal")
parser.add_argument("--et-client", default="et")
args = parser.parse_args()
if (args.quick_ack or args.early_repair) and args.via not in ("relay-v7", "v7"):
    parser.error("--quick-ack and --early-repair require v7")
native = args.via in ("relay-session", "relay-session1")
if native:
    args.meter = True
et = args.via == "et"
if et:
    args.counters = True
    if args.cost or args.mux:
        parser.error("ET supports steady counters only")
mosh = args.via == "mosh"
if mosh:
    args.meter = True
if args.meter:
    args.counters = True
    if args.cost or args.mux or not (mosh or args.via.startswith("relay")):
        parser.error("--meter measures steady UDP only, with Mosh or ReTern relay")
if args.drop_at is not None and (
    not args.meter or not 1 <= args.drop_at <= args.samples
):
    parser.error("--drop-at requires a metered UDP session and a valid input index")
if not 0 <= args.drop_min_bytes <= 65535 or (args.drop_min_bytes and not args.drop_at):
    parser.error("--drop-min-bytes needs --drop-at and a valid length")
if args.display and (not args.via.startswith("relay") or args.cost):
    parser.error("--display needs a ReTern relay and cannot use --cost")
if args.pause_every and not 1 <= args.pause_every < args.samples:
    parser.error("--pause-every needs at least two groups")
if args.period_ms < 0:
    parser.error("--period-ms must be nonnegative")
if args.prediction != "never" and not mosh:
    parser.error("prediction is a Mosh option")
if args.audit and (args.cost or args.via not in ("v4", "relay-v4")):
    parser.error("--audit is a separate v4 diagnostic run")
if args.cost:
    args.counters = True
if args.idle_s < 0 or ((args.idle_s or args.mux) and not args.cost):
    parser.error("idle and mux experiments require --cost and a nonnegative interval")
app = args.app
ssh = args.via.startswith("ssh")
agent_mode = args.via.startswith("relay")
name = f"bench-{os.getpid()}"
if args.counters and not (ssh or agent_mode or mosh or et):
    parser.error("--counters requires SSH or relay")
if not (1 <= args.samples <= 64 and args.gap_ms >= 0):
    parser.error("require 1-64 keys and nonnegative gap")
binary = shlex.quote(args.directory + "/" + args.exe)
ssh_opts = [
    "ssh",
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "StrictHostKeyChecking=yes",
    "-o",
    "Compression=yes" if args.via == "ssh-c" else "Compression=no",
    "-o",
    "ConnectTimeout=6",
]
version = (
    7
    if args.via in ("relay-v7", "v7")
    else 6
    if args.via in ("relay-v6", "v6")
    else 5
    if args.via in ("relay-v5", "v5")
    else 4
    if args.via in ("relay-v4", "v4")
    else 3
    if args.via in ("relay", "v3")
    else 2
)
mode = (
    "raw"
    if ssh
    else {2: "serve ", 3: "host ", 4: "host4 ", 5: "host5 ", 6: "host6 ", 7: "host7 "}[
        version
    ]
    + shlex.quote(args.ip + ":0")
    + " --"
)
program = {
    "nvim": "nvim -u NONE -i NONE -n",
    **drafts.COMMANDS,
    "echo": "python3 -u " + shlex.quote(args.directory + "/scripts/echo.py"),
    "paste": "python3 -u "
    + shlex.quote(args.directory + "/scripts/echo.py")
    + " paste",
    "scroll": "python3 -u "
    + shlex.quote(args.directory + "/scripts/echo.py")
    + " scroll",
    "clear": "python3 -u "
    + shlex.quote(args.directory + "/scripts/echo.py")
    + " clear",
    "redraw": "python3 -u "
    + shlex.quote(args.directory + "/scripts/echo.py")
    + " redraw",
}[app]
# Only a fresh scratch folder is opened in the remote TUI. Shell never reads its content.
setup = (
    drafts.SETUP
    + "unset RETERN_HOME\n"
    + f"""{"export TERN_TRACE=1" if "TERN_TRACE" in os.environ else ""}
{"export TERN_AUDIT=1" if args.audit else ""}
{"export TERN_EARLY_REPAIR=1" if args.early_repair else ""}
{"export TERN_QUICK_ACK=1" if args.quick_ack else ""}
"""
)
remote = (
    peer.et_command(args, setup, program)
    if et
    else peer.mosh_command(args, setup, program)
    if mosh
    else setup + f"{'/usr/bin/time -lp' if args.cost else ''} {binary} {mode} {program}"
)
proc = []


def spawn(cmd, stderr=None, env=None):
    p = sp.Popen(cmd, stderr=stderr, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0, env=env)
    proc.append(p)
    return p


def send(p, data):
    p.stdin.write(data)


def pump(pipe, events):
    # The raw pipe uses a read syscall per byte for readline. Buffer only
    # this direction. Keystrokes still reach the PTY without buffering.
    for line in io.BufferedReader(pipe):
        events.put(line.rstrip(b"\n"))
    events.put(None)


def relay(p, viewer, stats):
    while True:
        chunk = os.read(p.stdout.fileno(), 65536)
        if not chunk:
            viewer.stdin.close()
            return
        stats["pty"] += len(chunk)
        viewer.stdin.write(chunk)


def counters(pid):
    if agent_mode:
        line = sp.check_output([args.exe, "status", name], timeout=2).decode()
        values = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)}
        return {
            "tx": values["tx"],
            "rx": values["rx"],
            "packets_up": values["sent"],
            "packets_down": values["received"],
            "rtt_us": values["rtt_us"],
        }
    return tcp_counters(pid)


def tcp_counters(pid):
    rows = sp.check_output(
        ["ss", "-OtinpH", "dst", args.ip], text=True, timeout=3
    ).splitlines()
    (row,) = [r for r in rows if f"pid={pid}," in r]
    f = dict(re.findall(r"(\w+):([\d.]+)", row))
    return {
        "tx": int(f["bytes_sent"]),
        "rx": int(f["bytes_received"]),
        "packets_up": int(f["segs_out"]),
        "packets_down": int(f["segs_in"]),
        "rtt_us": round(float(f["rtt"]) * 1000),
        "mss": int(f["mss"]),
        "pmtu": int(f["pmtu"]),
    }


def run():
    with (
        ExitStack() as stack,
        tempfile.TemporaryDirectory() as tmp,
        tempfile.TemporaryFile(dir=tmp) as timing,
    ):
        stats = {"app": app, "via": args.via, "pty": 0, "observer": "buffered"}
        log = Path(tmp) / "ssh.log"
        control = Path(tmp) / "control"
        base = cost.ZERO
        if args.mux:
            master, stats["master_ms"] = cost.start_master(
                ssh_opts, args.host, control, proc
            )
            base = tcp_counters(master.pid)
            stats["master_traffic"] = cost.difference(base, cost.ZERO)
        command = remote
        if native:
            client_env = {
                **os.environ,
                "RETERN_HOME": str(Path(tmp) / "client"),
                "TERN_HOME": str(Path(tmp) / "client"),
                "TERN_SESSION_V1": "0",
            }
            pin = (
                sp.check_output([args.exe, "identity"], env=client_env, timeout=6)
                .decode()
                .strip()
            )
            if not re.fullmatch(r"[0-9a-f]{64}\.[0-9a-f]{64}", pin):
                raise RuntimeError("missing client pin")
            command = setup + 'export TERN_HOME="$work/tern" TERN_SESSION_STATS=1\n'
            if args.via == "relay-session1":
                command += "export TERN_SESSION_V1=1\n"
            command += f"{binary} serve-session {shlex.quote(args.ip + ':0')} {pin} --ttl 25 -- {program}"
        started = time.monotonic()
        server = spawn(
            ssh_opts
            + [
                "-S",
                str(control) if args.mux else "none",
                "-v",
                "-E",
                str(log),
                args.host,
                command,
            ],
            stderr=timing if args.cost else None,
        )
        tcp_pid = master.pid if args.mux else server.pid
        meter = None
        if et:
            sink = peer.et_client(args, server.stdout.readline(), tmp)
            proc.append(sink)
            tcp_pid = sink.pid
            viewer = spawn([args.exe, "observe"])
            threading.Thread(
                target=peer.pty_relay, args=(sink, viewer), daemon=True
            ).start()
        elif mosh:
            stdout, _ = server.communicate(timeout=12)
            if server.returncode:
                raise RuntimeError("Mosh SSH bootstrap failed")
            port, key = peer.parse_mosh(stdout)
            del stdout
            meter = stack.enter_context(peer.Meter(args.ip, port))
            sink = peer.mosh_client(args, meter, key)
            proc.append(sink)
            del key
            stats["prediction"] = args.prediction
            viewer = spawn([args.exe, "observe"])
            threading.Thread(
                target=peer.pty_relay, args=(sink, viewer), daemon=True
            ).start()
        elif ssh:
            viewer = spawn([args.exe, "observe"])
            threading.Thread(
                target=relay, args=(server, viewer, stats), daemon=True
            ).start()
            sink = server
        else:
            ticket = server.stdout.readline()
            stats["ticket_ms"] = round((time.monotonic() - started) * 1000, 2)
            if not ticket.startswith(
                b"SERVING " if native else f"TERN{version} ".encode()
            ):
                raise RuntimeError("no ticket")
            if args.meter:
                fields = ticket.split()
                ip, port = fields[1].decode().rsplit(":", 1)
                if ip != args.ip:
                    raise RuntimeError("unexpected remote address")
                meter = stack.enter_context(peer.Meter(ip, int(port)))
                fields[1] = f"{meter.local[0]}:{meter.local[1]}".encode()
                ticket = b" ".join(fields) + b"\n"
            if agent_mode:
                if native:
                    _, addr, server_pin = ticket.decode().split()
                    agent = spawn(
                        [args.exe, "open", name, addr, server_pin], env=client_env
                    )
                else:
                    agent = spawn([args.exe, "relay", name])
                    send(agent, ticket)
                agent.stdin.close()
                if agent.stdout.readline() != b"LISTENING\n":
                    raise RuntimeError("relay failed")
                if args.display:
                    stats["display"] = args.display
                    cmd = [args.exe, "join", name]
                    if args.display in ("predict", "fast"):
                        cmd.append(
                            "--predict"
                            if args.display == "predict"
                            else "--predict-fast"
                        )
                    sink = peer.frontend(cmd, timing)
                    proc.append(sink)
                    viewer = spawn([args.exe, "observe"])
                    threading.Thread(
                        target=peer.pty_relay, args=(sink, viewer, stats), daemon=True
                    ).start()
                else:
                    viewer = spawn([args.exe, "watch", name])
            else:
                viewer = spawn([args.exe, "probe"])
                send(viewer, ticket)
            if not args.display:
                sink = viewer
        events = queue.Queue()
        threading.Thread(target=pump, args=(viewer.stdout, events), daemon=True).start()
        frames = 0

        def wait_for(predicate, seconds=8):
            nonlocal frames
            end = time.monotonic() + seconds
            while True:
                try:
                    line = events.get(timeout=max(0, end - time.monotonic()))
                except queue.Empty:
                    raise TimeoutError(
                        f"screen condition timed out after {frames} frames"
                    ) from None
                if line is None:
                    raise RuntimeError("unexpected EOF")
                if line.startswith(b"REPLY "):
                    send(sink, bytes.fromhex(line[6:].decode()))
                    continue
                if not line.startswith(b"FRAME "):
                    continue
                frames += 1
                text = (
                    bytes.fromhex(line.split(b" ", 2)[2].decode())
                    .decode()
                    .replace(chr(160), " ")
                )
                if args.inspect and text.strip():
                    print(repr(text.strip()[:1200]), flush=True)
                if predicate(text):
                    return text

        if app == "nvim":
            wait_for(lambda s: "NVIM" in s or "Nvim" in s or s.count("~") >= 5)
            send(sink, b"i")
            wait_for(lambda s: "INSERT" in s)
        elif app in ("echo", "redraw", "scroll", "clear", "paste"):
            wait_for(lambda s: "READY" in s)
        else:
            drafts.ready(app, wait_for, lambda data: send(sink, data))
        stats["ready_ms"] = round((time.monotonic() - started) * 1000, 2)
        time.sleep(0.38)
        if args.counters:
            before = meter.snapshot() if meter else counters(tcp_pid)
            if args.cost:
                pids = [p.pid for p in proc]

                def sample_transport():
                    tcp = cost.difference(tcp_counters(tcp_pid), base)
                    udp = (
                        cost.difference(counters(tcp_pid), cost.ZERO)
                        if agent_mode
                        else cost.ZERO
                    )
                    return {"tcp": tcp, "udp": udp, "combined": cost.total(tcp, udp)}

                warm = sample_transport()
                stats["opening"] = warm
                if args.idle_s:
                    idle_start = cost.application_cost(pids)
                    t_idle = time.monotonic()
                    time.sleep(args.idle_s)
                    idle_stop = cost.application_cost(pids)
                    stats["idle_ms"] = round((time.monotonic() - t_idle) * 1000, 2)
                    post_idle = sample_transport()
                    stats["idle"] = {
                        k: cost.difference(post_idle[k], warm[k]) for k in warm
                    }
                    stats["idle_cpu_us"] = idle_stop["cpu_us"] - idle_start["cpu_us"]
                    warm = post_idle
                before = meter.snapshot() if meter else counters(tcp_pid)
                local_before = cost.application_cost(pids)
                start_window = time.monotonic()

        def expected(s):
            if app in ("nvim", "redraw", "scroll", "clear", "paste"):
                return any(row.startswith(text) for row in s.splitlines())
            if app == "echo":
                return "READY" + text in s
            return "› " + text in s or "❯ " + text in s

        text = ""
        delays = []
        if args.display:
            local_start = stats.get("local_bytes", 0)
        for ch in ("Q7w5tyspeedabcdefghijklmnopqrstu" * 4)[: args.samples]:
            if app == "paste":
                # Deterministic 48-byte blocks. One write and one verified screen per block.
                import random
                import string

                ch = "".join(
                    random.Random(7219 + len(delays)).choices(
                        string.ascii_letters + string.digits, k=48
                    )
                )
                text = ""
            text += ch
            if args.pause_every and delays and len(delays) % args.pause_every == 0:
                stats["pause_every"] = args.pause_every
                time.sleep(1.2)
            if args.drop_at == len(delays) + 1:
                time.sleep(0.45)
                meter.arm(args.drop_min_bytes)
            if args.display in ("predict", "fast"):
                probe = peer.PreviewProbe(ch.encode())
                sink.preview_probe = probe
            start = time.monotonic()
            send(sink, ch.encode())
            try:
                wait_for(expected)
            except TimeoutError as exc:
                exc.add_note(
                    f"app={app} via={args.via} display={args.display} "
                    f"sample={len(delays) + 1} last_ms={delays[-3:]} "
                    f"frontend_status={sink.poll()} observer_status={viewer.poll()}"
                )
                raise
            delays.append(round((time.monotonic() - start) * 1000, 2))
            if args.display in ("predict", "fast"):
                sink.preview_probe = None
                observed = probe.at
                stats.setdefault("preview_pty_ms", []).append(
                    round((observed - start) * 1000, 3)
                    if observed and observed >= start
                    else None
                )
                if args.drop_at == len(delays) and observed and args.period_ms >= 200:
                    # A quick first match can conceal a visible gap before
                    # reliable recovery. Observe that gap within this period.
                    until = start + args.period_ms / 1000
                    try:
                        wait_for(
                            lambda s: not expected(s), max(0, until - time.monotonic())
                        )
                    except TimeoutError:
                        stats["withdraw_ms"] = None
                    else:
                        stats["withdraw_ms"] = round(
                            (time.monotonic() - start) * 1000, 2
                        )
                        wait_for(expected)
                        stats["reappear_ms"] = round(
                            (time.monotonic() - start) * 1000, 2
                        )
            if args.period_ms:
                time.sleep(max(0, start + args.period_ms / 1000 - time.monotonic()))
            else:
                time.sleep(args.gap_ms / 1000)
            if args.drop_at == len(delays):
                dropped = meter.finish_key()
                if dropped < start:
                    raise RuntimeError("injection before target key")
                stats["drop_delay_ms"] = round((dropped - start) * 1000, 3)
        if args.counters:
            time.sleep(0.38)
            after = meter.snapshot() if meter else counters(tcp_pid)
            if meter:
                stats["udp_meter"] = True
                stats["dropped"] = meter.dropped.copy()
                if args.drop_at:
                    if len(meter.dropped) != 1:
                        raise RuntimeError("loss injection missed")
                    stats["drop_at"] = args.drop_at
                    if args.drop_min_bytes:
                        stats["drop_min_bytes"] = args.drop_min_bytes
                    stats["trigger_bytes"] = meter.trigger_bytes
            if args.cost:
                local_after = cost.application_cost(pids)
                stats["window_ms"] = round((time.monotonic() - start_window) * 1000, 2)
                stats["cpu_us"] = local_after["cpu_us"] - local_before["cpu_us"]
                if stats["cpu_us"] < 0:
                    raise RuntimeError("a measured thread exited during the window")
                stats["pss_kib"] = local_after["pss_kib"]
                stats["process_cost"] = {
                    k: cost.application_cost([pid])
                    for k, pid in zip(
                        (["master"] if args.mux else [])
                        + ["ssh"]
                        + (["relay"] if agent_mode else [])
                        + ["observer"],
                        pids,
                        strict=True,
                    )
                }
                closed = sample_transport()
                stats["window"] = {k: cost.difference(closed[k], warm[k]) for k in warm}
            stats["steady"] = {
                k: after[k] - before[k]
                for k in ("tx", "rx", "packets_up", "packets_down")
            }
            if not meter:
                stats["rtt_us"] = after["rtt_us"]
            if ssh:
                stats.update(mss=after["mss"], pmtu=after["pmtu"])
        if args.period_ms:
            stats["period_ms"] = args.period_ms
        else:
            stats["gap_ms"] = args.gap_ms
        stats["input_bytes_per_sample"] = 48 if app == "paste" else 1
        if args.display:
            # End the timed window before switching observers. A fresh watch
            # sees only the confirmed relay grid, even if the last guess lied.
            if not args.counters:
                time.sleep(0.38)
            send(sink, b"\x1d")
            if viewer.wait(timeout=8) or sink.wait(timeout=5):
                raise RuntimeError("display detach failed")
            # Count through the final 23-byte terminal restoration on detach.
            stats["local_bytes"] = stats.get("local_bytes", 0) - local_start
            viewer = spawn([args.exe, "watch", name])
            sink = viewer
            events = queue.Queue()
            threading.Thread(
                target=pump, args=(viewer.stdout, events), daemon=True
            ).start()
            wait_for(expected)
            stats["confirmed_final"] = True
        if app == "nvim":
            send(sink, b"\x1b:qa!\r")
        elif app in ("echo", "redraw", "scroll", "clear", "paste"):
            send(sink, b"\x04")
        else:
            for _ in range(3):
                if sink.poll() is not None:
                    break
                send(sink, b"\x03")
                time.sleep(0.25)
        status = viewer.wait(timeout=12)
        if (mosh or et) and sink.wait(timeout=5):
            raise RuntimeError(f"{args.via} client exited with error")
        if args.display in ("predict", "fast"):
            timing.seek(0)
            record = re.search(
                rb"^PREDICT ((?:\w+=\d+\s*)+)$", timing.read(), re.MULTILINE
            )
            if not record:
                raise RuntimeError("no local preview counters")
            counts = {
                k.decode(): int(v) for k, v in re.findall(rb"(\w+)=(\d+)", record[1])
            }
            if counts["predicted"] != sum(
                counts[k] for k in ("confirmed", "corrected", "expired", "cancelled")
            ):
                raise RuntimeError("unaccounted previews")
            stats["preview"] = counts
            stats["all_previews_confirmed"] = counts["confirmed"] == counts["predicted"]
        if et:
            server.stdin.close()
        if agent_mode and agent.wait(timeout=10):
            raise RuntimeError("relay exited with error")
        srv_status = server.wait(timeout=10)
        if status or srv_status:
            raise RuntimeError(f"client={status} server={srv_status}")
        match = re.search(
            r"Transferred: sent (\d+), received (\d+) bytes", log.read_text()
        )
        if args.cost:
            timing.seek(0)
            stats["mac"] = cost.parse_time(timing.read().decode(errors="replace"))
        if (
            args.via == "ssh-c"
            and not args.mux
            and "compression: zlib" not in log.read_text()
        ):
            raise RuntimeError("compression was not negotiated")
        if args.mux:
            used = cost.difference(tcp_counters(tcp_pid), base)
            stats.update(ssh_tx=used["tx"], ssh_rx=used["rx"])
        elif not match:
            raise RuntimeError("OpenSSH byte counters unavailable")
        else:
            stats.update(ssh_tx=int(match[1]), ssh_rx=int(match[2]))
        if not (ssh or mosh or et):
            summary = server.stdout.read().decode()
            marker = (
                "session state_bytes=" if args.via == "relay-session1" else "final=ok"
            )
            if marker not in summary:
                raise RuntimeError("no final verification")
            stats.update({k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", summary)})
        if args.quick_ack != ("quick_ack" in stats):
            raise RuntimeError("unexpected QUIC ACK policy")
        if args.early_repair != ("early_repairs" in stats):
            raise RuntimeError("unexpected repair policy")
        if mosh or native:
            wire = meter.snapshot()
            stats.update(udp_rx=wire["tx"], udp_tx=wire["rx"])
        # SSH logs are client-side, Quinn counters are server-side.
        stats["up"] = stats["ssh_tx"] + stats.get("udp_rx", 0)
        stats["down"] = stats["ssh_rx"] + stats.get("udp_tx", 0)
        if et:
            # The server supervisor's SSH socket excludes the ET data path.
            for key in ("up", "down", "ssh_tx", "ssh_rx"):
                stats.pop(key)
        stats.update(
            events=frames,
            ms=delays,
            median=round(statistics.median(delays), 2),
            p95=sorted(delays)[(95 * len(delays) - 1) // 100],
        )
        print(json.dumps(stats), flush=True)


try:
    run()
finally:
    if et and proc and proc[0].poll() is None:
        # Signal the remote supervisor before terminating the SSH transport.
        proc[0].stdin.close()
        try:
            proc[0].wait(timeout=6)
        except sp.TimeoutExpired:
            pass
    for p in reversed(proc):
        if p.poll() is None:
            try:
                p.terminate()
                p.wait(timeout=2)
            except sp.TimeoutExpired:
                p.kill()
                p.wait()
            except ProcessLookupError:
                p.wait()
