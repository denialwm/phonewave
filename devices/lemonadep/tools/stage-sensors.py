#!/usr/bin/env python3
"""Copy only the hashed LE2120 sensor files into an empty FastRPC root."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat

GROUPS = {'sensors/config', 'sensors/registry', 'odm/sensor/config'}
CONFIG = 'sensors/sns_reg.conf'
VERSION = 'sensors/sns_reg_version'
OUTPUT = b'file=output=/mnt/vendor/persist/sensors/registry/registry'
CONFIG_DIRS = {
    'sensors/config': '/vendor/etc/sensors/config',
    'odm/sensor/config': '/odm/etc/sensor/config',
}
REQUIRED = {CONFIG, 'socinfo/soc_id', 'socinfo/revision',
            'socinfo/hw_platform', 'socinfo/platform_version',
            'socinfo/platform_subtype', 'socinfo/platform_subtype_id'}


def read_regular(path):
    if not stat.S_ISREG(path.lstat().st_mode) or path.stat().st_size > 2 ** 20:
        raise ValueError(f'Expected a regular file of at most 1 MiB: {path}')
    return path.read_bytes()


def verify(source):
    root = source / 'hexagonrpcd'
    if root.is_symlink() or not root.is_dir():
        raise ValueError('Missing or linked FastRPC root')
    listing = read_regular(source / 'SHA256SUMS.sensors').decode('ascii')
    files, groups = {}, set()
    total = 0
    for line in listing.splitlines():
        match = re.fullmatch(r'([0-9a-f]{64})  ([A-Za-z0-9_./,+@-]{1,256})', line)
        if not match:
            raise ValueError('Malformed sensor manifest')
        digest, name = match.groups()
        rel = Path(name)
        if name in files or '..' in rel.parts or str(rel) != name:
            raise ValueError(f'Invalid path {name}')
        group = str(rel.parent)
        if name not in REQUIRED and name != VERSION and group not in GROUPS:
            raise ValueError(f'Unexpected sensor file {name}')
        path = root / rel
        if path.parent.resolve(strict=True) != root.resolve() / rel.parent:
            raise ValueError(f'Linked directory for {name}')
        data = read_regular(path)
        total += len(data)
        if total > 12 * 2 ** 20 or hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f'Invalid sensor input {name}')
        files[name] = data
        groups.add(group)
    if not REQUIRED <= files.keys() or not GROUPS <= groups:
        raise ValueError('Incomplete configuration, registry or platform information')
    if files['socinfo/soc_id'].strip() != b'415':
        raise ValueError('Expected SM8350')
    if VERSION in files:
        lines = files[CONFIG].split(b'\n')
        versions = [line for line in lines if line.startswith(b'version=')]
        outputs = [line for line in lines if line.startswith(b'file=output=')]
        if (len(versions) != 1 or not re.fullmatch(rb'version=[0-9]+', versions[0])
                or files[VERSION] != versions[0] + b'\0' or outputs != [OUTPUT]):
            raise ValueError('Incompatible sensor registry version or output path')
    return files


def ramdisk_layout(files):
    # The DSP looks up ../sns_reg_version relative to the registry entries.
    # Place both under the same read-only mapping in hexagonrpcd. Leave the
    # verified input tree and older snapshots without a marker unchanged.
    if VERSION not in files:
        return files
    out = {}
    for name, data in files.items():
        if name == CONFIG:
            data = b'\n'.join(line + b'/data' if line == OUTPUT else line
                              for line in data.split(b'\n'))
        elif name == VERSION:
            name = 'sensors/registry/sns_reg_version'
        elif name.startswith('sensors/registry/'):
            name = 'sensors/registry/data/' + Path(name).name
        out[name] = data
    return out


def config_times(files):
    # The sensor core uses the mtime to decide whether to import a JSON
    # file. Only look up entries we actually serve. The handset's index
    # can also contain paths left over from earlier firmware.
    if VERSION not in files:
        return {}
    try:
        index = json.loads(files['sensors/registry/sns_reg_config'])['sns_reg_config']
    except (KeyError, TypeError, ValueError) as exc:
        raise ValueError('Missing or invalid sensor registry index') from exc
    times = {}
    for name in files:
        path = Path(name)
        folder = CONFIG_DIRS.get(str(path.parent))
        if not folder:
            continue
        key = f'{folder}/{path.name}'
        entry = index.get(key) if isinstance(index, dict) else None
        if (not isinstance(entry, dict) or entry.get('type') != 'int'
                or not isinstance(entry.get('data'), str)
                or not re.fullmatch('[0-9]{1,10}', entry['data'])
                or int(entry['data']) > 0xffffffff):
            raise ValueError(f'Invalid sensor file time for {name}')
        times[name] = int(entry['data'])
    return times


def stage(source, target, ramdisk=False):
    files = verify(source)
    times = config_times(files)
    if ramdisk:
        files = ramdisk_layout(files)
    target.mkdir(mode=0o700)
    (target / 'dsp').mkdir(mode=0o700)
    for name, data in files.items():
        path = target / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open('xb') as out:
            out.write(data)
        if ramdisk and str(Path(name).parent) in CONFIG_DIRS:
            stamp = times.get(name, 0)
            os.utime(path, (stamp, stamp))
    print(f'Verified and staged {len(files)} sensor files')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('target', type=Path)
    parser.add_argument('--ramdisk', action='store_true',
                        help='arrange the verified inputs for the FastRPC server')
    args = parser.parse_args()
    os.umask(0o077)
    stage(args.source, args.target, args.ramdisk)


if __name__ == '__main__':
    main()
