#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Check the public LE2120 overlays without a phone or any vault files."""

import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

BOOT = Path(__file__).resolve().parents[1] / 'boot'


class BootOverlays(unittest.TestCase):
    def check_tree(self, mask):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            script = base / 'stage-overlay.sh'
            shutil.copy(BOOT / script.name, script)
            for name in ('tail', 'installed'):
                source = base / name
                shutil.copytree(BOOT / name, source, symlinks=True)
                dest = base / 'device'
                dest.mkdir(exist_ok=True)
                private = dest / 'root/.ssh'
                private.mkdir(mode=0o700, parents=True, exist_ok=True)
                secret = private / 'authorized_keys'
                secret.write_bytes(b'must stay private')
                secret.chmod(0o600)
                paths = [source, *source.rglob('*')]
                for path in paths:
                    if not path.is_symlink():
                        executable = path.is_dir() or (path.stat().st_mode & 0o100)
                        path.chmod((0o777 if executable else 0o666) & ~mask)
                subprocess.run([script, name, dest], check=True, umask=0o077)
                for path in paths:
                    out = dest / path.relative_to(source)
                    if path.is_symlink():
                        self.assertEqual(out.readlink(), path.readlink())
                        self.assertTrue(out.resolve(strict=True).is_relative_to(dest))
                        continue
                    if path.is_file():
                        self.assertEqual(out.read_bytes(), path.read_bytes())
                    expected = 0o755 if path.is_dir() or path.stat().st_mode & 0o100 else 0o644
                    self.assertEqual(stat.S_IMODE(out.stat().st_mode), expected, out)
                self.assertEqual(stat.S_IMODE(private.stat().st_mode), 0o700)
                self.assertEqual(stat.S_IMODE(secret.stat().st_mode), 0o600)
                self.assertEqual(secret.read_bytes(), b'must stay private')
            helper = base / 'device/libexec/lemonadep-cells'
            unit = base / 'device/systemd/system/usr-share-alsa-ucm2.mount'
            self.assertEqual(stat.S_IMODE(helper.stat().st_mode), 0o755)
            self.assertEqual(stat.S_IMODE(unit.stat().st_mode), 0o644)

    def test_only_public_overlays(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = subprocess.run(
                [BOOT / 'stage-overlay.sh', 'login', tmp],
                check=False, capture_output=True,
            )
            self.assertEqual(proc.returncode, 2)
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_private_checkout(self):
        self.check_tree(0o077)

    def test_shared_checkout(self):
        self.check_tree(0o002)


if __name__ == '__main__':
    unittest.main()
