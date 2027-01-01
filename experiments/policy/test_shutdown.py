"""An input racing with authenticated session shutdown must not hide truncation."""

import os
import secrets
import socket
import stat
import subprocess
import time
import unittest
from pathlib import Path


class WatchExit(unittest.TestCase):
    def check_end(self, trailer, expected):
        root = Path(f"/tmp/tern-{os.getuid()}")
        root.mkdir(mode=0o700, exist_ok=True)
        meta = root.lstat()
        self.assertTrue(stat.S_ISDIR(meta.st_mode))
        self.assertEqual((meta.st_uid, meta.st_mode & 0o077), (os.getuid(), 0))
        name = "end-" + secrets.token_hex(8)
        path = root / (name + ".sock")
        with socket.socket(socket.AF_UNIX) as relay:
            relay.bind(str(path))
            self.addCleanup(path.unlink)
            relay.listen()
            relay.settimeout(3)
            with subprocess.Popen(
                ["target/release/retern", "watch", name],
                stdin=subprocess.PIPE,
                stderr=subprocess.PIPE,
            ) as watch:
                try:
                    conn, _ = relay.accept()
                    with conn:
                        conn.settimeout(3)
                        self.assertEqual(conn.recv(1), b"J")
                        conn.sendall(b"Y")
                        conn.shutdown(socket.SHUT_RD)
                        watch.stdin.write(b"\x03")
                        watch.stdin.flush()
                        time.sleep(0.08)
                        if trailer and watch.poll() is None:
                            conn.sendall(trailer)
                    code = watch.wait(timeout=3)
                    self.assertEqual(code == 0, expected, watch.stderr.read())
                finally:
                    if watch.poll() is None:
                        watch.kill()

    def test_orderly(self):
        self.check_end(bytes(4), True)

    def test_truncated(self):
        self.check_end(bytes(3), False)

    def test_missing(self):
        self.check_end(b"", False)


if __name__ == "__main__":
    unittest.main()
