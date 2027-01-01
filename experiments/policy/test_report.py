"""Check the measurement boundary and guard against mixing captures."""

import unittest

from collect import HERE, order
from report import echo_pairs, read, validate


class Accounting(unittest.TestCase):
    def test_offsets_cannot_escape_the_meter_window(self):
        r = read(HERE / "main.jsonl")[0]
        args = next(order("main"))
        validate(*args, r, "main")
        r["event_offsets"][-1] = len(r["lengths"])
        with self.assertRaises(ValueError):
            validate(*args, r, "main")

    def test_packet_bytes_cannot_be_relabelled(self):
        r = read(HERE / "main.jsonl")[0]
        r["lengths"][0] *= -1
        with self.assertRaises(ValueError):
            validate(*next(order("main")), r, "main")

    def test_one_sided_offer_cannot_enable_fusion(self):
        r = read(HERE / "pilot.jsonl")[1]
        args = list(order("pilot"))[1]
        validate(*args, r, "pilot")
        r["cost_v3"] = 1
        with self.assertRaises(ValueError):
            validate(*args, r, "pilot")

    def test_classify_only_pairs_in_interior_intervals(self):
        stats = echo_pairs(
            [
                {
                    "event_offsets": [0, 2, 4, 6, 9],
                    "lengths": [36, -39, 34, -32, -28, 27, 34, -32, 28, 34, -33],
                }
            ],
            True,
        )
        self.assertEqual(stats["observed_pair_B"], {66: 1})
        self.assertEqual(stats["interior_intervals"], 3)
        self.assertEqual(stats["model_B_with_two_5B_ACKs"], 65)


if __name__ == "__main__":
    unittest.main()
