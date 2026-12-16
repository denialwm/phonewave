#!/usr/bin/env python3
"""Check AMB670YF01 compression and refresh in an active SM8350 DRM dump."""

import argparse
from pathlib import Path
import re
import struct


def read_block(dump, name):
    block = re.search(rf'^=+{re.escape(name)}=+\n((?:0x[^\n]+\n)+)', dump, re.M)
    if not block:
        raise ValueError(f'Missing {name} register block')
    registers = {}
    for line in block[1].splitlines():
        start, words = line.split(':', 1)
        for offset, word in enumerate(words.split()):
            registers[int(start, 16) + offset * 4] = int(word, 16)
    return registers


def panel_pps(kernel):
    source = kernel / 'drivers/gpu/drm/panel/panel-samsung-amb670yf01.c'
    match = re.search(r'mipi_dsi_dcs_write_seq_multi\(&dsi_ctx, 0x9e,([^)]*)\)',
                      source.read_text())
    if not match:
        raise ValueError('No panel PPS in the requested kernel source')
    pps = bytes(int(item, 0) for item in match[1].split(','))
    if len(pps) != 89 or pps[0] != 0x11:
        raise ValueError('Expected a DSC 1.1 PPS with 89 payload bytes')
    return pps


def encoder_pps(reg):
    # Reverse the DCE register packing in dpu_hw_dsc_1_2.c. This panel
    # accepts 4:4:4 RGB, with zeroed reserved fields and no native 4:2:x.
    pps = bytearray(89)
    main = reg[0x30]
    pps[0] = 0x10 | (main >> 28)
    pps[3] = (main & 15) << 4 | (main >> 6 & 15)
    flags = (main >> 20 & 1) << 5 | (main & 0x10)
    struct.pack_into('>HIIH', pps, 4, flags << 8 | (main >> 10 & 0x3ff),
                     reg[0x34], reg[0x38], reg[0x3c] & 0xffff)
    for index, offset in [(16, 0x40), (22, 0x48), (28, 0x50), (32, 0x54)]:
        struct.pack_into('>HH', pps, index, reg[offset] & 0xffff, reg[offset] >> 16)
    pps[21] = reg[0x44] & 0x3f
    pps[27] = reg[0x4c] & 31
    pps[36] = reg[0x5c] & 31
    pps[37] = reg[0x5c] >> 5 & 31
    struct.pack_into('>H', pps, 38, reg[0x60] & 0xffff)
    rc = reg[0x64]
    pps[40:44] = bytes([rc & 15, rc >> 8 & 31, rc >> 13 & 31,
                        (rc >> 20 & 15) << 4 | (rc >> 24 & 15)])
    for i in range(14):
        pps[44 + i] = reg[0x68 + 4 * (i // 4)] >> (8 * (i % 4)) & 255
    for i in range(15):
        group, bit = divmod(i, 5)
        low = reg[0x78 + 4 * group] >> (5 * bit) & 31
        high = reg[0x84 + 4 * group] >> (5 * bit) & 31
        bpg = reg[0x90 + 4 * group] >> (6 * bit) & 63
        struct.pack_into('>H', pps, 58 + 2 * i, low << 11 | high << 6 | bpg)
    return bytes(pps)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check-refresh', action='store_true',
                        help='require automatic refresh on every TE after the initial frame')
    parser.add_argument('kernel', type=Path)
    parser.add_argument('kms', type=Path)
    args = parser.parse_args()
    dump = args.kms.read_text()
    target = panel_pps(args.kernel)
    intf = read_block(dump, 'intf_1')
    config = intf[0x60]
    # Command mode preserves unrelated fields left by the bootloader.
    # Require DSC and the wide bus with the video data window disabled.
    required = (1 << 12) | (1 << 0)
    mask = required | (1 << 4)
    print(f'INTF_1 CONFIG2 = {config:#010x}, mask {mask:#010x}, expected {required:#010x}')
    valid = (config & mask) == required
    if args.check_refresh:
        auto = intf[0x2b4]
        print(f'INTF_1 TEAR_AUTOREFRESH_CONFIG = {auto:#010x}, expected 0x80000001')
        valid &= auto == 0x80000001
        status = re.search(r'^intf:\s*1\b.*?underrun:\s*(\d+)', dump, re.M)
        if status:
            print(f'INTF_1 underruns = {status[1]}')
            valid &= int(status[1]) == 0
    for name in ('dce_0_0_enc', 'dce_0_1_enc'):
        reg = read_block(dump, name)
        if not reg[0x30]:
            raise SystemExit(f'{name} disabled. Capture /sys/kernel/debug/dri/0/kms while active')
        actual = encoder_pps(reg)
        changes = [f'{i}={a:02x}/{b:02x}' for i, (a, b) in enumerate(zip(actual, target))
                   if a != b]
        print(f'{name} matches {len(target) - len(changes)}/{len(target)} bytes')
        if changes:
            valid = False
            print('PPS index=encoder/panel', ' '.join(changes))
    return 0 if valid else 1


if __name__ == '__main__':
    raise SystemExit(main())
