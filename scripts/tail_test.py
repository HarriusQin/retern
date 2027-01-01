"""Regression checks against the committed tail experiment."""

import copy
import unittest
from pathlib import Path

import tail_summary as tail

FOLDER = Path(__file__).resolve().parents[1] / "results" / "tail"


class Checks(unittest.TestCase):
    def test_pooled_single_keys_exclude_paste_and_keep_cold_samples(self):
        result = tail.summary(FOLDER)["single_keys"]
        for mode in ("predict", "fast", "mosh", "ssh"):
            self.assertEqual(result[mode]["n"], 256)
            self.assertEqual(len(result[mode]["first_ms"]), 8)
        self.assertEqual(result["fast"]["preview"]["predicted"], 248)
        self.assertEqual(result["fast"]["under_1ms"], 244)

    def test_comparison_is_controlled_and_complete(self):
        rows = tail.read(FOLDER, "paired")
        for changes in (
            {"observer": "old"},
            {"quick_ack": 1},
            {"early_repairs": 0},
            {"confirmed_final": False},
            {"guard_rejects": 1},
            {"preview_pty_ms": [None] * 32},
            {"via": "ssh"},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tail.paired([{**rows[0], **changes}, *rows[1:]])
        with self.assertRaises(ValueError):
            tail.paired(rows[:-1])
        with self.assertRaises(ValueError):
            tail.paired([*rows, rows[0]])

    def test_drop_must_be_in_window_and_observable(self):
        rows = tail.read(FOLDER, "network")
        gap = next(i for i, r in enumerate(rows) if r["case"] == "gap")
        for changes in (
            {"drop_delay_ms": 260},
            {"dropped": [27]},
            {"dropped": [37, 38]},
            {"reappear_ms": 100},
            {"withdraw_ms": None},
        ):
            trial = copy.deepcopy(rows)
            trial[gap].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tail.network(trial)
