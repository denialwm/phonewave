#!/usr/bin/env python3
"""Emit LE2120 F.23 MPSS extents. Verify every range against mcopy first."""

import hashlib
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

IMAGE_SHA256 = '04c63bd4fa36195b9610d29be43ae0ed0e4e0bcdfd884223b554a6d883d99db3'


def index(image):
    with image.open('rb') as disk, tempfile.TemporaryDirectory() as tmp:
        if hashlib.file_digest(disk, 'sha256').hexdigest() != IMAGE_SHA256:
            raise ValueError('not an LE2120 F.23 modem partition')
        disk.seek(0)
        boot = disk.read(512)
        sector, spc, reserved, nfats, roots = struct.unpack_from('<HBHBH', boot, 11)
        fatsz, = struct.unpack_from('<H', boot, 22)
        if boot[54:62] != b'FAT16   ' or sector != 4096 or not fatsz:
            raise ValueError('unexpected FAT layout')
        first = reserved + nfats * fatsz + (roots * 32 + sector - 1) // sector
        pattern = '::/image/modem.*'
        subprocess.run(['mcopy', '-i', image, pattern, tmp], check=True)
        files = subprocess.check_output(['mshowfat', '-i', image, pattern], text=True)
        rows = {}
        for line in files.splitlines():
            m = re.fullmatch(r'::/image/(modem\.(?:mdt|b\d\d)) <(\d+)(?:-(\d+))?>', line)
            if not m or m[1] in rows:
                raise ValueError(f'unexpected filename or fragmented file: {line}')
            name, start, end = m[1], int(m[2]), int(m[3] or m[2])
            data = (Path(tmp) / name).read_bytes()
            offset = first + (start - 2) * spc
            size = len(data)
            if not (end - start) * sector * spc < size <= (end - start + 1) * sector * spc:
                raise ValueError(f'invalid cluster range for {name}')
            disk.seek(offset * sector)
            if disk.read(size) != data:
                raise ValueError(f'{name} differs from mcopy')
            rows[name] = f'{offset} {size} {hashlib.sha256(data).hexdigest()} {name}'
        if len(rows) != 27 or 'modem.mdt' not in rows or set(rows) != {p.name for p in Path(tmp).iterdir()}:
            raise ValueError('incomplete MPSS image')
        return '\n'.join(rows[k] for k in sorted(rows))


if __name__ == '__main__':
    print(index(Path(sys.argv[1])))
