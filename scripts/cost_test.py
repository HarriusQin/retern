"""Local sanity checks for phase boundaries and Linux process counters."""

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from cost import application_cost, difference, parse_time, total


class Cost(unittest.TestCase):
    def test_phase(self):
        a = {"tx": 13, "rx": 41, "packets_up": 2, "packets_down": 7}
        b = {"tx": 37, "rx": 53, "packets_up": 3, "packets_down": 8}
        self.assertEqual(
            difference(b, a), {"tx": 24, "rx": 12, "packets_up": 1, "packets_down": 1}
        )
        self.assertEqual(total(a, b)["rx"], 94)
        with self.assertRaises(ValueError):
            difference(a, b)

    def test_linux_counter_format(self):
        # Exercise the same parser on both platforms, including multiple threads.
        with tempfile.TemporaryDirectory() as tmp:
            proc = Path(tmp)
            pid = proc / "42"
            for thread, runtime in enumerate((5100, 6200)):
                task = pid / "task" / str(thread)
                task.mkdir(parents=True)
                (task / "schedstat").write_text(f"{runtime} 42 7\n")
            (pid / "smaps_rollup").write_text("Rss: 999 kB\nPss: 450 kB\n")
            with patch("cost.Path", return_value=proc):
                self.assertEqual(
                    application_cost([42, 42]), {"cpu_us": 11, "pss_kib": 450}
                )

    @unittest.skipUnless(sys.platform == "linux", "live counters require Linux /proc")
    def test_local(self):
        a = application_cost([os.getpid()])
        self.assertGreater(a["pss_kib"], 0)
        sum(range(100000))
        self.assertGreaterEqual(application_cost([os.getpid()])["cpu_us"], a["cpu_us"])

    def test_mac(self):
        sample = (
            "real 1.20\nuser 0.01\nsys 0.03\n  1638400  maximum resident set size\n"
        )
        self.assertEqual(parse_time(sample), {"cpu_ms": 40, "maxrss_kib": 1600})


if __name__ == "__main__":
    unittest.main()
