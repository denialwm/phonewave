"""Check a 4K-LBA GPT pair (primary LBA 0..5, backup last 5 LBAs) and build dodge's new table.

Only for the 256 GB OnePlus 13: the table of any other disk is refused.

check PRIMARY BACKUP
    verify signatures, structural geometry, both header CRCs, both entry-array CRCs,
    and that the two entry arrays are identical.
build PRIMARY BACKUP OUTDIR USERDATA_END DENIAL_START PARTUUID
    shrink userdata (entry 14) to end at USERDATA_END, add 'denial' (Linux filesystem,
    entry 15) from DENIAL_START to the last usable LBA, write new primary and backup.
"""
import struct
import sys
import uuid
import zlib

BS = 4096
HDR = struct.Struct('<8sIIIIQQQQ16sQIII')
# The last LBA of the 256 GB phone's disk (252,715,204,608 bytes).
LAST_LBA = 61698047
LINUX_FS = uuid.UUID('0fc63daf-8483-4772-8e79-3d69d8477de4')


def parse(blob, hdr_lba_in_blob, ent_lba_in_blob):
    h = list(HDR.unpack(blob[hdr_lba_in_blob * BS:hdr_lba_in_blob * BS + 92]))
    n, size = h[11], h[12]
    assert size >= 128 and n > 0, f'bad entry geometry n={n} size={size}'
    assert n * size <= 4 * BS, f'entry array {n * size} exceeds 4 LBAs ({4 * BS})'
    ents = blob[ent_lba_in_blob * BS:ent_lba_in_blob * BS + n * size]
    return h, bytearray(ents)


def header_bytes(h):
    h = list(h)
    h[3] = 0
    raw = HDR.pack(*h)
    h[3] = zlib.crc32(raw) & 0xffffffff
    return HDR.pack(*h)


def check(primary, backup):
    assert len(primary) == 6 * BS, f'primary len {len(primary)} != {6 * BS}'
    assert len(backup) == 5 * BS, f'backup len {len(backup)} != {5 * BS}'
    ph, pe = parse(primary, 1, 2)
    bh, be = parse(backup, 4, 0)
    for name, h, e in (('primary', ph, pe), ('backup', bh, be)):
        assert h[0] == b'EFI PART', name
        assert h[2] == 92, f'{name} header size {h[2]} != 92'
        assert header_bytes(h) == HDR.pack(*h), f'{name} header CRC'
        assert (zlib.crc32(e) & 0xffffffff) == h[13], f'{name} entries CRC'
    assert ph[10] == 2, f'primary entries LBA {ph[10]} != 2'
    assert bh[10] == ph[6] - 4, f'backup entries LBA {bh[10]} != {ph[6] - 4}'
    assert ph[11] == bh[11], f'entry counts differ: {ph[11]} vs {bh[11]}'
    assert ph[12] == bh[12], f'entry sizes differ: {ph[12]} vs {bh[12]}'
    assert len(pe) <= 4 * BS, f'len(pe) {len(pe)} > {4 * BS}'
    assert pe == be, 'entry arrays differ'
    assert ph[5] == 1 and bh[5] == ph[6] and bh[6] == 1, 'header LBAs'
    return ph, pe, bh


def entries(e, size):
    for i in range(len(e) // size):
        x = e[i * size:(i + 1) * size]
        if x[:16] != b'\0' * 16:
            start, end = struct.unpack('<QQ', x[32:48])
            yield i, start, end, x[56:128].decode('utf-16-le').rstrip('\0')


def main():
    if len(sys.argv) < 4:
        sys.exit(f'usage: {sys.argv[0]} check PRIMARY BACKUP | build PRIMARY BACKUP OUTDIR USERDATA_END DENIAL_START PARTUUID')
    cmd = sys.argv[1]
    primary = open(sys.argv[2], 'rb').read()
    backup = open(sys.argv[3], 'rb').read()
    ph, pe, bh = check(primary, backup)
    if ph[6] != LAST_LBA:
        sys.exit(f'this disk ends at LBA {ph[6]}, not {LAST_LBA}: not a 256 GB OnePlus 13, nothing written')
    size = ph[12]
    used = list(entries(pe, size))
    print(f'ok: {len(used)} entries in use, last usable {ph[8]}, backup header at {ph[6]}')
    if cmd == 'check':
        return
    if cmd != 'build' or len(sys.argv) != 8:
        sys.exit(f'usage: {sys.argv[0]} build PRIMARY BACKUP OUTDIR USERDATA_END DENIAL_START PARTUUID')
    out, ud_end, lx_start, partuuid = sys.argv[4], int(sys.argv[5]), int(sys.argv[6]), uuid.UUID(sys.argv[7])
    last = ph[8]
    (ud_i, ud_start, _, _), = [u for u in used if u[3] == 'userdata']
    assert ud_i == 14, f'expected userdata at index 14, got {ud_i}'
    assert ud_start <= ud_end < lx_start <= last, 'invalid LBA ordering'
    assert ud_end == lx_start - 1, f'expected contiguous ud_end ({ud_end}) == lx_start - 1 ({lx_start - 1})'
    assert all(end < ud_start or i == ud_i for i, _, end, _ in used), 'userdata is not the last partition'
    free = next(i for i in range(len(pe) // size) if pe[i * size:i * size + 16] == b'\0' * 16)
    assert free == 15, f'expected first free slot at index 15, got {free}'
    pe[ud_i * size + 40:ud_i * size + 48] = struct.pack('<Q', ud_end)
    new = LINUX_FS.bytes_le + partuuid.bytes_le + struct.pack('<QQQ', lx_start, last, 0)
    new += 'denial'.encode('utf-16-le').ljust(72, b'\0')
    pe[free * size:(free + 1) * size] = new.ljust(size, b'\0')
    crc = zlib.crc32(pe) & 0xffffffff
    ph[13] = crc
    bh[13] = crc
    new_primary = bytearray(primary)
    new_primary[BS:BS + 92] = header_bytes(ph)
    new_primary[2 * BS:2 * BS + len(pe)] = pe
    new_backup = bytearray(backup)
    new_backup[4 * BS:4 * BS + 92] = header_bytes(bh)
    new_backup[0:len(pe)] = pe
    check(bytes(new_primary), bytes(new_backup))
    open(f'{out}/sda-primary-lba0-5.bin', 'wb').write(new_primary)
    open(f'{out}/sda-backup-lba{ph[6] - 4}-{ph[6]}.bin', 'wb').write(new_backup)
    print(f'userdata entry {ud_i}: {ud_start}-{ud_end}; denial entry {free}: {lx_start}-{last} partuuid {partuuid}')


if __name__ == '__main__':
    main()
