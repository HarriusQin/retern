"""Run with python3 -m unittest discover -s experiments/economics."""

import unittest

import model as m


class Accounting(unittest.TestCase):
    def test_integer_crossovers(self):
        for fee in (-100, -7, 0, 7, 100):
            for saving in (-7, -2.5, 0, 2.5, 7):
                band = m.crossing(fee, saving)
                for n in range(1, 150):
                    inside = (
                        bool(band)
                        and band[0] <= n
                        and (band[1] is None or n <= band[1])
                    )
                    self.assertEqual(inside, fee - saving * n <= 0)

    def test_variable_width_and_fusion(self):
        self.assertEqual(m.envelope(), (33, 38))
        self.assertEqual(m.envelope(True), (33, 32))
        self.assertEqual(m.envelope(False, 63, (6, 6)), (34, 39))
        self.assertEqual(m.envelope(False, 64, (6, 6)), (34, 40))
        self.assertEqual(m.envelope(True, 1, (0, 0)), (28, 27))
        for off in (0, 16384):
            with self.assertRaises(ValueError):
                m.envelope(False, off)

    def test_direction_and_size(self):
        d = {"tx": 56, "rx": 33, "packets_up": 2, "packets_down": 1}
        m.check_lengths(d, [28, -33, 28])
        self.assertEqual(m.volume(d, 28), 173)
        for lengths in ([28, 33, 28], [56, -33], [24, -33, 32], [28, -33, 27]):
            with self.assertRaises(ValueError):
                m.check_lengths(d, lengths)

    def test_counters_are_disjoint(self):
        r = m.read(m.HERE / "measurements.jsonl")[0]
        m.check(r)
        for phase in ("opening", "through_window", "steady"):
            broken = {**r, phase: {**r[phase], "tx": r[phase]["tx"] + 1}}
            with self.assertRaises(ValueError):
                m.check(broken)

    def test_seed_screen_is_not_repeated(self):
        train = [
            {"lengths": [36, -1200, -508, 27, 28, -148, 34, -150, 34, -150, 34, -150]}
        ]
        self.assertEqual(m.scroll_slope(train, 0), ([34, 150], 184))
        self.assertEqual(m.scroll_slope(train, 28), ([34, 150], 240))

    def test_holdout_is_not_used_for_training(self):
        rows = m.read(m.HERE / "measurements.jsonl")
        original = m.model(rows)
        row = next(
            r
            for r in rows
            if r["app"] == "scroll" and r["via"] == "ssh" and len(r["ms"]) == 48
        )
        for phase in ("steady", "through_window"):
            row[phase]["rx"] += 1000
        changed = m.model(rows)
        before = original["payload"]["scroll"]
        after = changed["payload"]["scroll"]
        self.assertEqual(before["first_screen"], after["first_screen"])
        self.assertEqual(before["ssh"]["predicted48"], after["ssh"]["predicted48"])
        self.assertEqual(before["ssh"]["actual48"] + 1000, after["ssh"]["actual48"])
        with self.assertRaises(ValueError):
            m.model(rows[:-1])


if __name__ == "__main__":
    unittest.main()
