import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/'tools'))
from probe import validate


class ProbeTests(unittest.TestCase):
    def test_response(self):
        ok = bytes([2, 4, 0, 0, 0, 0, 0])
        for cmd, payload in [(0x2d, bytes([1, 1, 0, 0])),
                             (0x24, bytes([1, 6, 0, 1, 1, 1, 2, 1, 8]))]:
            def frame(data):
                return struct.pack('<BHHH', 2, 1, cmd, len(data)) + data
            valid = frame(ok + payload)
            validate(valid, cmd)
            for end in range(len(valid)):
                with self.assertRaises(ValueError):
                    validate(valid[:end], cmd)
            for data in (ok, payload, ok*2 + payload, ok + payload*2,
                         ok[:-1] + b'\1' + payload, ok + payload + b'\0'):
                with self.assertRaises(ValueError):
                    validate(frame(data), cmd)
            with self.assertRaises(ValueError):
                validate(valid, cmd+1)


if __name__ == '__main__':
    unittest.main()
