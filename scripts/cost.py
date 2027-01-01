"""Counters for owned benchmark processes. No terminal data is retained."""

import re
import subprocess as sp
import time
from pathlib import Path

FIELDS = ("tx", "rx", "packets_up", "packets_down")
ZERO = dict.fromkeys(FIELDS, 0)


def difference(b, a):
    result = {k: b[k] - a[k] for k in FIELDS}
    if min(result.values()) < 0:
        raise ValueError("non-monotonic transport counters")
    return result


def total(a, b):
    return {k: a[k] + b[k] for k in FIELDS}


def application_cost(pids):
    ns = pss = 0
    for pid in set(pids):
        base = Path("/proc") / str(pid)
        smaps = (base / "smaps_rollup").read_text()
        pss += int(re.search(r"^Pss:\s+(\d+)", smaps, re.MULTILINE)[1])
        for t in (base / "task").iterdir():
            ns += int((t / "schedstat").read_text().split()[0])
    return {"cpu_us": ns // 1000, "pss_kib": pss}


def parse_time(text):
    cpu = round(
        sum(
            float(re.search("^" + name + r"\s+([\d.]+)", text, re.MULTILINE)[1])
            for name in ("user", "sys")
        )
        * 1000
    )
    return {
        "cpu_ms": cpu,
        "maxrss_kib": int(re.search(r"(\d+)\s+maximum resident set size", text)[1])
        // 1024,
    }


def start_master(ssh_opts, host, path, procs):
    cmd = [*ssh_opts, "-S", str(path)]
    t = time.monotonic()
    master = sp.Popen([*cmd, "-M", "-N", host], stdin=sp.DEVNULL, stdout=sp.DEVNULL)
    procs.append(master)
    while master.poll() is None and time.monotonic() - t < 12:
        if (
            path.exists()
            and not sp.run(
                [*cmd, "-O", "check", host], capture_output=True, check=False
            ).returncode
        ):
            return master, round((time.monotonic() - t) * 1000, 2)
        time.sleep(0.01)
    raise RuntimeError("private SSH control master unavailable")
