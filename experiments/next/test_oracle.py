import itertools
import random
import unittest

from oracle import parse, solve


class Optimal(unittest.TestCase):
    def test_deadline_and_priority(self):
        rows = [(0, 1, [6]), (10, 0, [5, 6]), (13, 0, [1, 3, 7])]
        self.assertEqual(solve(rows, 3, 0), (9, [1, 3]))
        self.assertEqual(solve(rows, 2, 0), (12, [1, 2, 3]))
        rows[1] = (10, 1, [5, 6])
        self.assertEqual(solve(rows, 999, 0), (12, [1, 2, 3]))

    def test_brute_force(self):
        rng = random.Random(12)
        for _ in range(80):
            n = rng.randint(2, 9)
            rows = [
                (
                    10 * i,
                    rng.randrange(3) == 0,
                    [rng.randint(1, 60) for _ in range(min(4, i + 1))],
                )
                for i in range(n)
            ]
            delay, fee = rng.choice((0, 20, 50)), rng.choice((0, 22))
            costs = []
            for bits in itertools.product((False, True), repeat=n - 1):
                path = [0] + [i + 1 for i, t in enumerate((*bits, True)) if t]
                cost = 0
                for i, j in itertools.pairwise(path):
                    t, _, p = rows[j - 1]
                    if (
                        j - i > len(p)
                        or t - rows[i][0] > delay
                        or any(r[1] for r in rows[i : j - 1])
                    ):
                        break
                    cost += p[j - i - 1] + fee
                else:
                    costs.append(cost)
            self.assertEqual(solve(rows, delay, fee)[0], min(costs))

    def test_reject_incomplete_or_inconsistent_capture(self):
        for lines in (
            [],
            ["TN f 0 1 1 21 12"],
            ["TN end 1 0"],
            ["TN f 0 1 1 21 12", "TN end 1 1"],
            ["TN f 2 1 1 21 12", "TN f 1 2 0 9 7 12", "TN end 2 0"],
        ):
            with self.assertRaises(ValueError):
                parse(lines)

    def test_repair_pins_the_already_published_target(self):
        rows, _ = parse(
            [
                "TN f 0 17 1 9 10",
                "TN f 1 18 0 7 12 8",
                "TN repair 2 18",
                "TN f 3 19 1 8 13 9 6",
                "TN end 3 0",
            ]
        )
        self.assertEqual(solve(rows, 100, 0), (35, [1, 2, 3]))
        with self.assertRaises(ValueError):
            parse(["TN f 0 17 1 9 10", "TN repair 2 18", "TN end 1 0"])
