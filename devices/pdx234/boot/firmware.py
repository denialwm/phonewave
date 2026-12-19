#!/usr/bin/env python3
"""Stage only checked, model-wide files from the matching stock build."""

import hashlib
import struct
import sys
from pathlib import Path

WLAN = "ath12k/WCN7850/hw2.0"
BOARD = (
    b"bus=pci,vendor=17cb,device=1107,subsystem-vendor=17cb,"
    b"subsystem-device=1107,qmi-chip-id=2,qmi-board-id=49"
)


def entry(kind, data):
    return struct.pack("<II", kind, len(data)) + data + bytes(-len(data) % 4)


def board_file(bdf, regdb):
    # Sony's firmware/kiwi links point at etc/wifi, not the generic
    # bdwlan.e31 that also exists on the modem partition.
    name = entry(0, BOARD)
    return (
        b"QCA-ATH12K-BOARD\0".ljust(20, b"\0")
        + entry(0, name + entry(1, bdf))
        + entry(1, name + entry(1, regdb))
    )


def stage(vendor, dest):
    hashes = Path(__file__).with_name("vendor.sha256").read_text()
    known = {
        path: digest for digest, path in (line.split() for line in hashes.splitlines())
    }

    def read(name):
        data = (vendor / name).read_bytes()
        if hashlib.sha256(data).hexdigest() != known[name]:
            raise ValueError(f"stock firmware mismatch: {name}")
        return data

    def put(name, data):
        path = dest / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_bytes(data)

    for name in ("cs40l20.bin", "cs40l25a_a2h.bin", "cs40l25a_a2h.wmfw"):
        put(name, read("firmware/" + name))
    for name in ("a740_sqe.fw", "gmu_gen70200.bin"):
        put("qcom/" + name, read("firmware/" + name))
    put("qcom/sm8550/Sony/pdx234/vpu30_4v.mbn", read("firmware/vpu30_4v.mbn"))
    for side in ("L", "R"):
        for suffix in ("wmfw", "bin"):
            stem = "cs35l45-dsp1-spk-prot"
            put(
                f"cirrus/{stem}-xperia-pdx234-{side.lower()}.{suffix}",
                read(f"firmware/{side}-{stem}.{suffix}"),
            )
    for name in ("hmtbtfw20.tlv", "hmtnv20.b31"):
        put("qca/" + name, read("bt_firmware/image/" + name))
    for src, target in (
        ("amss20.bin", "amss.bin"),
        ("phy_ucode20.elf", "m3.bin"),
        ("qdss_trace_config_v2.cfg", "qdss.cfg"),
    ):
        put(f"{WLAN}/{target}", read("firmware_mnt/image/kiwi/" + src))
    regdb = read("etc/wifi/regdb.bin")
    put(f"{WLAN}/regdb.bin", regdb)
    put(f"{WLAN}/board-2.bin", board_file(read("etc/wifi/bdwlan.e31"), regdb))


if __name__ == "__main__":
    stage(Path(sys.argv[1]), Path(sys.argv[2]))
