#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Exercise the two release layouts without firmware or a cross compiler."""

import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

BOOT = Path(__file__).resolve().parents[1] / 'boot'
RELEASE = '7.3.10-devices111-lemonadep'


class Release(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.artifacts = self.root / 'artifacts'
        self.artifacts.mkdir()
        self.modules = self.root / 'modules-root'
        deps = self.modules / 'lib/modules' / RELEASE / 'modules.dep.bin'
        deps.parent.mkdir(parents=True)
        deps.write_bytes(b'deps')
        self.deps = deps
        self.manifest = self.root / 'manifest.json'
        self.manifest.write_text(json.dumps({'release': RELEASE}))
        (self.artifacts / 'Image').write_bytes(b'Linux ' + RELEASE.encode() + b'\0dtb')
        (self.artifacts / 'lemonadep.dtb').write_bytes(b'dtb')
        (self.artifacts / 'System.map').write_text('symbols\n')
        (self.artifacts / 'kernel.config').write_text(
            'CONFIG_BUILTIN_DTB_NAME="qcom/sm8350-oneplus-lemonadep"\n')

    def verify(self, *args, error=None):
        result = subprocess.run([BOOT / 'verify-release.py', self.root, *args],
                                capture_output=True, text=True)
        if error is None:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)

    def test_shared(self):
        self.verify('--shared', '111')
        self.verify('--shared', '112', error='Wrong device or release')
        self.verify('111', error='Wrong device or release')
        self.manifest.write_text(json.dumps({'release': RELEASE, 'device': 'lemonade'}))
        self.verify('--shared', error='Wrong device or release')

    def test_integrity(self):
        def digest(path):
            return hashlib.sha256(path.read_bytes()).hexdigest()

        index = self.artifacts / 'modules.sha256'
        index.write_text(f'{digest(self.deps)}  {self.deps.relative_to(self.modules)}\n')
        (self.artifacts / 'Module.symvers').write_text('versions\n')
        hashes = {p.name: digest(p) for p in self.artifacts.iterdir()}
        self.manifest.write_text(json.dumps(
            {'release': RELEASE, 'device': 'lemonadep', 'sha256': hashes}))
        self.verify('111')
        self.verify('--shared')
        self.deps.write_bytes(b'changed')
        self.verify('--shared', error='Module digest check failed')
        index.unlink()
        self.verify('--shared', error='Missing release artifact: modules.sha256')

    def test_built_in_tree(self):
        dtb = self.artifacts / 'lemonadep.dtb'
        dtb.write_bytes(b'wrong')
        self.verify('--shared', error='Wrong built-in tree')
        dtb.write_bytes(b'')
        self.verify('--shared', error='Missing release artifact: lemonadep.dtb')

    def test_config(self):
        (self.artifacts / 'kernel.config').write_text(
            'CONFIG_BUILTIN_DTB_NAME="qcom/sm8350-oneplus-lemonade"\n')
        self.verify('--shared', error='Wrong built-in device tree selection')


if __name__ == '__main__':
    unittest.main()
