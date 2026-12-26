import errno
import unittest
from unittest.mock import patch

from discover import *


def packet(typ, seq, data):
    return struct.pack("=IHHII", 16 + len(data), typ, 0, seq, 0) + data


class Sock:
    def __init__(self, deny=0, found=False):
        self.sent = []
        self.q = []
        self.deny = deny
        self.found = found

    def sendto(self, msg, addr):
        typ, seq, cmd = struct.unpack_from("=H2xI4xB", msg, 4)
        if typ == CTRL:
            info = attr(1, 35) + attr(7, attr(1, attr(1, b"events\0") + attr(2, 46)))
            self.q.append(packet(CTRL, seq, b"\x01\x01\0\0" + info))
        else:
            self.sent.append(cmd)
            if cmd == START:
                assert msg[20:] == attr(1, 0) + attr(13, 8)
                if self.found:
                    self.q.append(packet(35, 0, bytes([FOUND, 1, 0, 0]) + attr(1, 0)))
            self.q.append(
                packet(
                    NL_ERROR,
                    seq,
                    struct.pack("=i", -errno.EIO if cmd == self.deny else 0),
                )
            )

    def recvfrom(self, size):
        return self.q.pop(0), (0, 0)

    def setsockopt(self, *args):
        assert args == (270, 1, 46)


class TestControl(unittest.TestCase):
    def test_off(self):
        s = Sock()
        Reader(s, 0).cycle(0)
        self.assertEqual(s.sent, [UP, DOWN])

    def test_timeout(self):
        s = Sock()
        with patch("select.select", return_value=([], [], [])):
            Reader(s, 0).cycle(2)
        self.assertEqual(s.sent, [UP, START, STOP, DOWN])

    def test_early(self):
        s = Sock(found=True)
        reader = Reader(s, 0)
        reader.cycle(45)
        self.assertTrue(reader.found)
        self.assertEqual(s.sent, [UP, START, DOWN])

    def test_fail(self):
        s = Sock(deny=START)
        with self.assertRaises(OSError):
            Reader(s, 0).cycle(2)
        self.assertEqual(s.sent, [UP, START, DOWN])

    def test_other_device(self):
        s = Sock()
        r = Reader(s, 0)
        s.q.append(packet(35, 0, bytes([FOUND, 1, 0, 0]) + attr(1, 1)))
        r.receive()
        self.assertFalse(r.found)

    def test_malformed(self):
        with self.assertRaises(ValueError):
            list(attrs(b"\0" * 4))
        with self.assertRaises(ValueError):
            list(messages(b"\0" * 16))
