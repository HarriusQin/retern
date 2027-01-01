"""Alternating v6/v7/SSH baselines. All text in AI CLIs stays unsubmitted."""

from shared_matrix import APPS, run


def cases():
    for i in range(2):
        for app in APPS:
            modes = ("relay-v6", "relay-v7", "ssh")
            for mode in modes if i == 0 else reversed(modes):
                yield i + 1, app, mode


if __name__ == "__main__":
    run(cases())
