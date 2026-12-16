#!/usr/bin/env python3
"""Reads one module's calibration from a stock ACDB and writes it as an m4
definition of AudioReach topology words, for a topology whose module the
kernel configures from the topology when its graph opens.

Usage: acdbcal.py ACDB NAME SUBGRAPH IID [KEY=VALUE...]

prints define(`NAME', `WORDS'), WORDS being the module's private data as the
kernel reads it (include/uapi/sound/snd_ar_tokens.h, struct
audioreach_module_priv_data): a 16-byte header of the size, the type
SND_SOC_AR_TPLG_MODULE_CFG_TYPE and two reserved words, then the SET_CFG
parameter list of instance IID, one entry per parameter ID, sorted. The
parameters are those of every calibration entry of sub-graph SUBGRAPH whose
keys the KEY=VALUE pairs all match, keyless entries included; a later entry
replaces an earlier one's parameter.

The layout is that of the open AudioReach graph services' ACDB parser
(acdb_parser.h, acdb_data_proc.c): chunks; per sub-graph, calibration key
tables and look-ups into the definition and data-offset tables over a data
pool.
"""
import struct
import sys

MODULE_CFG = 0x01001006
USAGE = 'usage: acdbcal.py ACDB NAME SUBGRAPH IID [KEY=VALUE...]'


class Acdb:
    def __init__(self, path):
        with open(path, 'rb') as f:
            self.d = f.read()
        if self.d[:4] != b'ACDB':
            raise ValueError(f'{path}: not an ACDB file')
        self.chunks = {}
        off = 12
        while off + 8 <= len(self.d):
            cid, size = struct.unpack_from('<4sI', self.d, off)
            self.chunks[cid.decode('latin1')] = off + 8
            off += 8 + size
        self.pool = self.chunks['POOL']

    def u32s(self, off, n):
        return list(struct.unpack_from(f'<{n}I', self.d, off))

    def counted(self, off):
        """A u32 count and that many u32s."""
        return self.u32s(off + 4, self.u32s(off, 1)[0])

    def entry(self, off_def, off_dot):
        """The (iid, pid, payload) list of one calibration entry."""
        d = self.chunks['CDDE'] + off_def
        n = self.u32s(d, 1)[0]
        pairs = [self.u32s(d + 4 + 8 * i, 2) for i in range(n)]
        out = []
        for (iid, pid), dot in zip(pairs, self.counted(self.chunks['CDDO'] + off_dot)):
            size = self.u32s(self.pool + dot, 1)[0]
            out.append((iid, pid, self.d[self.pool + dot + 4:self.pool + dot + 4 + size]))
        return out

    def calibration(self, sg, iid, ckv):
        """The module's parameters in sub-graph sg for the key vector ckv."""
        o = self.chunks['CSLU']
        n = self.u32s(o, 1)[0]
        o += 4
        params = {}
        for _ in range(n):
            sgid, entries = self.u32s(o, 2)
            tables = [self.u32s(o + 8 + 8 * i, 2) for i in range(entries)]
            o += 8 + 8 * entries
            if sgid != sg:
                continue
            for key_table, lookup in tables:
                keys = self.counted(self.chunks['CAKT'] + key_table)
                lo = self.chunks['CDLU'] + lookup
                ne = self.u32s(lo, 2)[1]
                lo += 8
                for _ in range(ne):
                    e = self.u32s(lo, len(keys) + 3)
                    lo += 4 * (len(keys) + 3)
                    if any(ckv.get(k) != v for k, v in zip(keys, e)):
                        continue
                    for i, pid, payload in self.entry(e[len(keys)], e[len(keys) + 1]):
                        if i == iid:
                            params[pid] = payload
        return params


def words(iid, params):
    """The module's private data, as the topology's words."""
    body = b''
    for pid in sorted(params):
        p = params[pid]
        body += struct.pack('<IIII', iid, pid, len(p), 0) + p + b'\0' * (-len(p) % 8)
    w = [16 + len(body), MODULE_CFG, 0, 0] + list(struct.unpack(f'<{len(body) // 4}I', body))
    return ',\n'.join(','.join(f'0x{x:08x}' for x in w[i:i + 4]) for i in range(0, len(w), 4))


def main():
    if len(sys.argv) < 5:
        sys.exit(USAGE)
    acdb, name, sg, iid = sys.argv[1], sys.argv[2], int(sys.argv[3], 0), int(sys.argv[4], 0)
    ckv = {}
    for kv in sys.argv[5:]:
        k, _, v = kv.partition('=')
        ckv[int(k, 0)] = int(v, 0)
    params = Acdb(acdb).calibration(sg, iid, ckv)
    if not params:
        sys.exit(f'{acdb}: no calibration of module {iid:#x} in sub-graph {sg:#x}')
    print(f"define(`{name}', `{words(iid, params)}')dnl")


if __name__ == '__main__':
    main()
