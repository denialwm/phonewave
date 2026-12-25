#!/usr/bin/env python3
"""Read this handset's SSC configuration into a private staging tree."""
import argparse
import hashlib
import io
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess
import tarfile

ROOTS = {
    'vendor/etc/sensors/config': 'sensors/config',
    'vendor/etc/sensors/sns_reg_config': 'sensors/sns_reg.conf',
    'odm/etc/sensor/config': 'odm/sensor/config',
    'mnt/vendor/persist/sensors/registry/registry': 'sensors/registry',
    'mnt/vendor/persist/sensors/registry/sns_reg_version': 'sensors/sns_reg_version',
}
INFO = ('soc_id', 'revision', 'hw_platform', 'platform_subtype',
        'platform_subtype_id', 'platform_version')


def translate(name):
    if not re.fullmatch(r'[a-zA-Z0-9_./,+@-]{1,256}', name):
        raise ValueError(f'Unexpected path spelling {name!r}')
    path = PurePosixPath(name)
    if path.is_absolute() or '..' in path.parts or str(path) != name:
        raise ValueError(f'Unexpected relative path {path}')
    for root, dest in ROOTS.items():
        if path.is_relative_to(root):
            return Path(dest) / path.relative_to(root)
    raise ValueError(f'Not in the sensor folders: {name}')


def collect(serial):
    def adb(*args):
        return subprocess.check_output(['adb', '-s', serial, *args], timeout=35)

    def root(cmd):
        return adb('exec-out', 'su', '-c', cmd)

    if (adb('shell', 'getprop', 'ro.product.model').strip() != b'LE2120'
            or adb('shell', 'getprop', 'ro.boot.slot_suffix').strip() != b'_a'
            or root('id -u').strip() != b'0'):
        raise ValueError('Expected rooted ColorOS A on LE2120')
    info = {('socinfo/' + k): root('cat /sys/devices/soc0/' + k) for k in INFO}
    if info['socinfo/soc_id'].strip() != b'415':
        raise ValueError('Unexpected SoC')
    for key, value in info.items():
        if not re.fullmatch(rb'[A-Za-z0-9_ .-]{1,80}\n?', value):
            raise ValueError(key)
    paths = shlex.join(ROOTS)
    regular = root(f'cd / && find {paths} ! -type f ! -type d')
    if regular:
        raise ValueError('Non-regular sensor input')
    entries = root(f'cd / && find {paths} -type f -exec sha256sum {{}} +')
    hashes = {}
    for line in entries.decode().splitlines():
        sha, name = line.split(None, 1)
        translate(name)
        if not re.fullmatch('[a-f0-9]{64}', sha):
            raise ValueError('Invalid source hash')
        hashes[name] = sha
    if not all(any(PurePosixPath(f).is_relative_to(d) for f in hashes) for d in ROOTS):
        raise ValueError('Missing configuration or registry')
    print(len(hashes), 'sensor files to verify')
    data = root('cd / && tar -cf - ' + paths)
    staged = {Path(k): v for k, v in info.items()}
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:') as tar:
        for item in tar:
            if item.isdir():
                continue
            dest = translate(item.name)
            if not item.isreg() or item.size > 2**20 or dest in staged:
                raise ValueError(f'Unsafe sensor file {item.name}')
            part = tar.extractfile(item).read()
            if hashlib.sha256(part).hexdigest() != hashes.pop(item.name):
                raise ValueError(f'Source changed while reading {item.name}')
            staged[dest] = part
    if hashes or sum(map(len, staged.values())) > 12 * 2**20:
        raise ValueError('Unexpected archive contents')
    return staged


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('serial')
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    staged = collect(args.serial)
    args.output.mkdir(mode=0o700)
    listing = []
    for path, data in sorted(staged.items()):
        target = args.output / 'hexagonrpcd' / path
        target.parent.mkdir(exist_ok=True, parents=True)
        target.write_bytes(data)
        listing.append(f'{hashlib.sha256(data).hexdigest()}  {path}\n')
    (args.output / 'SHA256SUMS.sensors').write_text(''.join(listing))
    print(len(listing), 'files including SoC attributes,', sum(map(len, staged.values())), 'bytes')


if __name__ == '__main__':
    main()
