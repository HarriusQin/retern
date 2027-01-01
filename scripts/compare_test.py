"""Accounting checks for the offline comparison, without a live connection."""

import subprocess
import sys
import unittest

import compare
from compare_summary import group, summarize


class Accounting(unittest.TestCase):
    def row(self, mode="ssh"):
        return {
            "via": mode,
            "round": 1,
            "app": "echo",
            "ms": [40] * 32,
            "gap_ms": 25,
            "input_bytes_per_sample": 1,
            "steady": {"tx": 11, "rx": 17, "packets_up": 2, "packets_down": 1},
        }

    def test_tcp_udp_header_floor_and_weight(self):
        a = self.row()
        b = {**a, "round": 2, "ms": [60] * 32}
        tcp = summarize([a, b])
        self.assertEqual(tcp["window_B"], 28)
        self.assertEqual(tcp["min_ipv4_B"], 148)
        self.assertEqual(tcp["p50_ms"], 50)
        self.assertEqual(tcp["p95_ms"], 60)
        self.assertEqual(summarize([self.row("mosh")])["min_ipv4_B"], 112)

    def test_incomplete_or_duplicated_runs_are_not_averaged(self):
        row = self.row()
        with self.assertRaises(ValueError):
            group([row], tcp=True)
        with self.assertRaises(ValueError):
            group([row, row], tcp=True)

    def test_mixed_observers_are_rejected(self):
        old = self.row()
        with self.assertRaisesRegex(ValueError, "observer"):
            group([old, {**old, "round": 2, "observer": "buffered"}], tcp=True)

    def test_timeout_of_driver_and_stubborn_child(self):
        cmd = [
            sys.executable,
            "-c",
            "import subprocess,sys,time;subprocess.Popen([sys.executable,'-c','import time,signal;signal.signal(signal.SIGTERM,signal.SIG_IGN);time.sleep(12)']);time.sleep(12)",
        ]
        with self.assertRaises(subprocess.TimeoutExpired):
            compare.run_driver(cmd, timeout=0.3, grace=0.2)

    def test_prediction_is_separate(self):
        row = {**self.row("mosh"), "prediction": "adaptive", "udp_meter": True}
        with self.assertRaisesRegex(ValueError, "prediction"):
            group([row])
        row = {
            **self.row("relay-v7"),
            "udp_meter": True,
            "frames": 7,
            "verified": 7,
            "context_resets": 0,
        }
        with self.assertRaisesRegex(ValueError, "repair"):
            compare.validate({**row, "early_repairs": 0}, 32)
        with self.assertRaisesRegex(ValueError, "ACK"):
            compare.validate({**row, "quick_ack": 1}, 32)
        for key in (
            {"display": "fast"},
            {"display": "predict"},
            {"preview": {"predicted": 0}},
        ):
            with self.assertRaisesRegex(ValueError, "prediction"):
                compare.validate({**row, **key}, 32)


if __name__ == "__main__":
    unittest.main()
