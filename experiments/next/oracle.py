"""Exact shortest path on a trace of bounded, explicitly priced transitions."""

import argparse
import json
from pathlib import Path

HORIZON = 8


def solve(rows, delay, fee):
    """Row t,mandatory,costs has edges from each of the previous K states."""
    if delay < 0 or fee < 0:
        raise ValueError("negative constraint")
    total, prev = [0], [-1]
    for j, (t, _, edge) in enumerate(rows, 1):
        best = None
        for k, price in enumerate(edge, 1):
            i = j - k
            if i < 0 or t - rows[i][0] > delay or (k > 1 and rows[i][1]):
                break
            candidate = (total[i] + price + fee, i)
            if best is None or candidate < best:
                best = candidate
        if best is None:
            raise ValueError("no feasible path")
        total.append(best[0])
        prev.append(best[1])
    path, j = [], len(rows)
    while j:
        path.append(j)
        j = prev[j]
    return total[-1], path[::-1]


def parse(lines):
    rows, events, done, last, seq = [], [], False, -1, None
    for text in lines:
        if not text.startswith("TN "):
            continue
        if done:
            raise ValueError("mixed connections")
        _, kind, *values = text.split()
        v = list(map(int, values))
        if kind == "end":
            if v != [len(rows), 0]:
                raise ValueError("truncated trace")
            done = True
            continue
        if not v or min(v) < 0 or v[0] < last:
            raise ValueError("bad clock or value")
        last = v[0]
        if kind == "f":
            t, n, required, selected, *edges = v
            if (
                (seq is not None and n != seq + 1)
                or not n
                or required not in (0, 1)
                or len(edges) != min(len(rows) + 1, HORIZON)
                or min(edges) <= 0
                or selected <= 0
                or (seq is None and not required)
            ):
                raise ValueError("bad frame")
            rows.append((t, required, edges))
            seq = n
        elif (
            kind
            not in {"key", "pty", "ack", "repair", "reject", "grid", "write", "resize"}
            or len(v) != 2
        ):
            raise ValueError("unknown event")
        if kind == "repair":
            if not rows or v[1] != seq:
                raise ValueError("repair is not for the latest published state")
            t, _, edges = rows[-1]
            rows[-1] = (t, 1, edges)
        if kind == "reject" and rows:
            # A rejection may refer to an earlier packet. The actual
            # replacement is always the latest absolute state.
            t, _, edges = rows[-1]
            rows[-1] = (t, 1, edges)
        events.append([kind, *v])
    if not done or not rows:
        raise ValueError("missing trace")
    return rows, events


def summary(lines, fee=22):
    rows, events = parse(lines)
    base = sum(r[2][0] + fee for r in rows)
    result = {
        "frames": len(rows),
        "required": sum(r[1] for r in rows),
        "all_B": base,
        "fee": fee,
    }
    for ms in (0, 4, 8, 16, 32):
        cost, path = solve(rows, ms * 1000, fee)
        result[str(ms)] = {"cost_B": cost, "saved_B": base - cost, "kept": len(path)}
    return result, events


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("input", type=Path)
    ap.add_argument("--fee", type=int, default=22)
    p = ap.parse_args()
    for line in p.input.read_text().splitlines():
        record = json.loads(line)
        if "timeline" in record:
            result, _ = summary(record["timeline"], p.fee)
            print(json.dumps({"case": record["case"], **result}))
