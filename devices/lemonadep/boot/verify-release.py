#!/usr/bin/env python3
"""Check the kernel release before packing a OnePlus 9 Pro boot image."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('root', type=Path)
parser.add_argument('number', nargs='?')
parser.add_argument('--shared', action='store_true', help='accept the devices/README.md release layout')
args = parser.parse_intermixed_args()
root = args.root
number = re.escape(args.number) if args.number else '[1-9][0-9]*'
manifest = json.loads((root / 'manifest.json').read_text())
release = manifest['release']
device = manifest.get('device', 'lemonadep' if args.shared else None)
if device != 'lemonadep' or not re.fullmatch(rf'[0-9][0-9a-zA-Z.+_-]*-devices{number}-lemonadep', release):
    raise SystemExit(f'Wrong device or release in {root}')


def nonempty(path):
    return path.is_file() and path.stat().st_size > 0


mods = root / 'modules-root/lib/modules'
if [p.name for p in mods.iterdir()] != [release] or not nonempty(mods / release / 'modules.dep.bin'):
    raise SystemExit('Missing or mismatched kernel modules')
artifacts = root / 'artifacts'
required = ('Image', 'lemonadep.dtb', 'kernel.config', 'System.map')
# devices/README.md requires only a release string. Keep the full integrity
# checks for build-release.sh output, including when used for a shared root.
indexed = not args.shared or 'sha256' in manifest or (artifacts / 'modules.sha256').exists()
if indexed:
    required += ('modules.sha256', 'Module.symvers')
for name in required:
    if not nonempty(artifacts / name):
        raise SystemExit(f'Missing release artifact: {name}')
    if indexed:
        with (artifacts / name).open('rb') as f:
            if hashlib.file_digest(f, 'sha256').hexdigest() != manifest.get('sha256', {}).get(name):
                raise SystemExit(f'Artifact digest mismatch: {name}')
image = (artifacts / 'Image').read_bytes()
if (artifacts / 'lemonadep.dtb').read_bytes() not in image or release.encode() not in image:
    raise SystemExit('Wrong built-in tree or kernel version')
expected = 'CONFIG_BUILTIN_DTB_NAME="qcom/sm8350-oneplus-lemonadep"'
if expected not in (artifacts / 'kernel.config').read_text().splitlines():
    raise SystemExit('Wrong built-in device tree selection')
if indexed:
    result = subprocess.run(['sha256sum', '-c', '--quiet', '../artifacts/modules.sha256'],
                            cwd=root / 'modules-root')
    if result.returncode:
        raise SystemExit('Module digest check failed')
