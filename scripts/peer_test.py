"""Exercise only loopback test sockets, never a real session."""

import socket
import unittest
from unittest.mock import patch

import et_host
from peer import Meter, PreviewProbe, parse_mosh


class Comparison(unittest.TestCase):
    def test_split_preview(self):
        for i in range(1, 9):
            marker = b"\x1b[4mQ\x1b[0m"
            p = PreviewProbe(b"Q")
            p.feed(b"prior" + marker[:i], 1)
            self.assertIsNone(p.at)
            p.feed(marker[i:] + b"more", 2)
            p.feed(marker, 3)
            self.assertEqual(p.at, 2)

    def test_count_and_drop_once(self):
        with (
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server,
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client,
        ):
            server.bind(("127.0.0.1", 0))
            server.settimeout(2)
            client.settimeout(0.4)
            with Meter(*server.getsockname()) as m:
                client.sendto(b"abc", m.local)
                data, peer = server.recvfrom(64)
                self.assertEqual(data, b"abc")
                m.arm()
                server.sendto(b"prior", peer)
                self.assertEqual(client.recv(64), b"prior")
                client.sendto(b"next", m.local)
                self.assertEqual(server.recv(64), b"next")
                server.sendto(b"blocked", peer)
                server.sendto(b"ok", peer)
                self.assertEqual(client.recv(64), b"ok")
                self.assertEqual(
                    m.snapshot(),
                    {"tx": 7, "rx": 14, "packets_up": 2, "packets_down": 3},
                )
                self.assertEqual(m.dropped, [7])
                self.assertEqual(m.trigger_bytes, 4)

    def test_minimum_return_size_filters_only_the_injected_drop(self):
        with (
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server,
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client,
        ):
            server.bind(("127.0.0.1", 0))
            server.settimeout(1)
            client.settimeout(1)
            with Meter(*server.getsockname()) as m:
                m.arm(5)
                client.sendto(b"key", m.local)
                _, addr = server.recvfrom(4096)
                for msg in (b"tiny", b"12345", b"larger"):
                    server.sendto(msg, addr)
                self.assertEqual(client.recv(4096), b"tiny")
                self.assertEqual(client.recv(4096), b"larger")
                self.assertEqual(m.dropped, [5])
                self.assertEqual(m.snapshot()["rx"], 15)
                self.assertIsNotNone(m.finish_key())

    def test_unmatched_drop_must_not_leak_into_a_later_key(self):
        with (
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server,
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client,
        ):
            server.bind(("127.0.0.1", 0))
            client.settimeout(1)
            server.settimeout(1)
            with Meter(*server.getsockname()) as m:
                m.arm(5)
                client.sendto(b"key", m.local)
                _, addr = server.recvfrom(64)
                server.sendto(b"tiny", addr)
                self.assertEqual(client.recv(64), b"tiny")
                with self.assertRaisesRegex(RuntimeError, "target"):
                    m.finish_key()
                server.sendto(b"later", addr)
                self.assertEqual(client.recv(64), b"later")
                self.assertEqual(m.dropped, [])

    def test_et_cleanup_filters_the_private_session(self):
        ps = "124 /owned/etterminal\n125 /owned/etterminal\n126 /other/app\n"
        args = [
            "/owned/etterminal --serverfifo /tmp/owned/et.sock\n",
            "/owned/etterminal --serverfifo /tmp/other/et.sock\n",
        ]
        with patch.object(et_host.sp, "check_output", side_effect=[ps, *args]):
            self.assertEqual(list(et_host.helpers("/tmp/owned/et.sock")), [124])

    def test_no_secret_in_bootstrap_errors(self):
        self.assertEqual(
            parse_mosh(b"\nMOSH CONNECT 60444 " + b"A" * 22 + b"\n"), (60444, "A" * 22)
        )
        for invalid in (
            b"",
            b"MOSH CONNECT 99999 private",
            b"MOSH CONNECT 1000 private",
        ):
            with self.assertRaisesRegex(ValueError, "^invalid Mosh bootstrap$"):
                parse_mosh(invalid)


if __name__ == "__main__":
    unittest.main()
