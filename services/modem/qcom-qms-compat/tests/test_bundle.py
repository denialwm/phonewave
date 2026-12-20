import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/'tools'))
from dual import rename
from extract import verify


class TestRuntime(unittest.TestCase):
    def test_corrupt_dependency(self):
        with tempfile.TemporaryDirectory() as tmp:
            # The policy is deliberately never copied to a tracked file.
            path = Path(tmp)/'qms.policy'
            path.write_bytes(b'wrong build')
            with self.assertRaises(ValueError):
                verify(path.parent, 'policy.sha256')

    def test_bad_input(self):
        for b in [b'', bytes(128), b'not ELF']:
            with self.assertRaises(ValueError):
                rename(b)

    def test_separate_binder_abis(self):
        root = Path('build/root/qms')
        for name in ('libbindnd.so', 'libbinder_ndk.so'):
            blob = (root/name).read_bytes()
            self.assertIn(b'libbindnd.so\0', blob)
            self.assertIn(b'SYSBINDER\0', blob)
            with self.assertRaises(ValueError):
                rename(blob)
        self.assertIn(b'libbinder.so\0', (root/'libbinder.so').read_bytes())

    def test_uid_access(self):
        root = Path('build/root')
        for f in [root, *root.rglob('*')]:
            self.assertFalse(f.is_symlink())
            self.assertFalse(f.stat().st_mode & 0o022, f)
            expected = 5 if f.is_dir() or f.name in ('qprop','qms','linker64') else 4
            self.assertEqual(f.stat().st_mode & 7, expected, f)

if __name__ == '__main__':
    unittest.main()
