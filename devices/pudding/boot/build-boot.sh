#!/bin/zsh
# Build the Xiaomi 17's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware the image does not carry, the compiled AudioReach topology and
# tail/. The boot userspace is the init_boot image of image/init-boot; no
# device access.
# Usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-pudding, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu -o pipefail
N=${1:?number}
shift
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/pudding
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=${0:A:h}
# Stock boot_a.img of OS3.0.335.0.XPCEUXM, the header and AVB footer template.
TEMPLATE=$V/backups/slot-a-20261101/boot_a.img
OUT=$P/releases/devices-$N-pudding
mkdir -p $V/boot
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
echo "e7772e35d2500274c8480941b8a3a659256f815986bdeaf5f458dbbae08cdad2  $TEMPLATE" | sha256sum -c --quiet
[[ -e $OUT/manifest.json ]] || $P/tools/devices-build pudding $N "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
mkdir -p $T/device $T/device/firmware/qcom/kaanapali $T/device/firmware/ath12k/WCN7860/hw2.0 $T/device/firmware/qca $T/device/firmware/qfp
cp -a $HERE/tail/. $T/device/

# Verify and stage GPU microcode and WCN7860 Wi-Fi firmware/board data from the vault.
(cd $V/firmware && grep -E ' (vendor-firmware/gen80200_(sqe\.fw|gmu\.bin|aqe\.fw)|vendor-firmware_mnt/image/peach/(amss20\.bin|aux_ucode20\.elf|phy_ucode20\.elf|qdss_trace_config_v2\.cfg|regdb\.bin|bd_p3gl\.elf))$' SHA256SUMS | sha256sum -c --quiet)
cp $V/firmware/vendor-firmware/gen80200_{sqe.fw,gmu.bin,aqe.fw} $T/device/firmware/qcom/
PEACH=$V/firmware/vendor-firmware_mnt/image/peach
# The WCN7860's program is the Pad 4's, WLAN.GNG.2.0-01536, as on the RedMagic:
# it is the one that has kept Wi-Fi connected through sleep. The board data,
# regdb and trace configuration stay the phone's.
WLAN=ath12k/WCN7860/hw2.0
(cd ${V:h}/iceland/firmware/tail && grep -E " $WLAN/(amss|aux_ucode|m3)\.bin\$" SHA256SUMS | sha256sum -c --quiet)
cp ${V:h}/iceland/firmware/tail/$WLAN/{amss,aux_ucode,m3}.bin $T/device/firmware/$WLAN/
cp $PEACH/qdss_trace_config_v2.cfg $T/device/firmware/ath12k/WCN7860/hw2.0/qdss.cfg
cp $PEACH/regdb.bin $T/device/firmware/ath12k/WCN7860/hw2.0/regdb.bin
cp $PEACH/bd_p3gl.elf $T/device/firmware/ath12k/WCN7860/hw2.0/board.bin

# Extract Xiaomi's Brahma Bluetooth firmware and board 0x3e NVM directly from
# the stock bluetooth_a.img FAT12 backup and verify their hashes.
python3 - $V/backups/slot-a-20261101/bluetooth_a.img $T/device/firmware/qca <<'PY'
import os, struct, sys

img_path, out_dir = sys.argv[1], sys.argv[2]
want = {"brhbtfw20.tlv", "brhbtnv20.b3e"}
with open(img_path, "rb") as f:
    bs = f.read(512)
    bps, spc, rsv, nfats, root_ent = struct.unpack_from("<HBHBH", bs, 11)
    spf = struct.unpack_from("<H", bs, 22)[0]
    root_off = (rsv + nfats * spf) * bps
    data_off = root_off + root_ent * 32
    f.seek(rsv * bps)
    fat = f.read(spf * bps)

    def next_clu(clu):
        off = clu + (clu // 2)
        v = struct.unpack_from("<H", fat, off)[0]
        return (v >> 4) if (clu & 1) else (v & 0xfff)

    def read_chain(clu, sz=None):
        buf = bytearray()
        seen = set()
        while 2 <= clu < 0xff8 and clu not in seen:
            seen.add(clu)
            f.seek(data_off + (clu - 2) * spc * bps)
            buf += f.read(spc * bps)
            clu = next_clu(clu)
        return bytes(buf[:sz]) if sz is not None else bytes(buf)

    def parse_entries(raw):
        out, lfn = {}, []
        for i in range(0, len(raw), 32):
            e = raw[i:i+32]
            if len(e) < 32 or e[0] == 0:
                break
            if e[0] == 0xe5:
                lfn = []
                continue
            attr = e[11]
            if attr == 0x0f:
                chars = e[1:11] + e[14:26] + e[28:32]
                lfn.insert(0, chars.decode("utf-16-le", errors="ignore").split("\x00")[0].rstrip("\uffff"))
                continue
            if attr & 0x08:
                lfn = []
                continue
            if lfn:
                name = "".join(lfn)
                lfn = []
            else:
                n = e[0:8].decode("ascii", errors="ignore").strip()
                ext = e[8:11].decode("ascii", errors="ignore").strip()
                name = f"{n}.{ext}" if ext else n
            clu = struct.unpack_from("<H", e, 26)[0]
            sz = struct.unpack_from("<I", e, 28)[0]
            out[name.lower()] = (name, clu, sz)
        return out

    f.seek(root_off)
    root = parse_entries(f.read(root_ent * 32))
    img = parse_entries(read_chain(root["image"][1]))
    for key in sorted(want):
        name, clu, sz = img[key]
        with open(os.path.join(out_dir, key), "wb") as out:
            out.write(read_chain(clu, sz))
PY
(cd $T/device/firmware/qca && sha256sum -c --quiet <<'SUMS'
11f144d5bd80f8f61efaefbef6331faded0b97b7ffe1e2a5f529e07797af56b6  brhbtfw20.tlv
39be94062b4264585d66800df10716176d621f223ab90f0b1256b6415222c497  brhbtnv20.b3e
SUMS
)

# Extract Qualcomm's QFS4008 fingerprint trusted app segments from stock
# modem_a.img (FAT16) and assemble them into one ELF, verifying its hash.
python3 - $V/backups/slot-a-20261101/modem_a.img $T/device/firmware/qfp/fp_qcom_v1.elf <<'PY'
import struct, sys

img_path, out_elf = sys.argv[1], sys.argv[2]
with open(img_path, "rb") as f:
    bs = f.read(512)
    bps, spc, rsv, nfats, root_ent = struct.unpack_from("<HBHBH", bs, 11)
    spf = struct.unpack_from("<H", bs, 22)[0]
    root_off = (rsv + nfats * spf) * bps
    data_off = root_off + root_ent * 32
    f.seek(rsv * bps)
    fat = f.read(spf * bps)

    def read_chain(clu, sz=None):
        buf, seen = bytearray(), set()
        while 2 <= clu < 0xfff8 and clu not in seen:
            seen.add(clu)
            f.seek(data_off + (clu - 2) * spc * bps)
            buf += f.read(spc * bps)
            clu = struct.unpack_from("<H", fat, clu * 2)[0]
        return bytes(buf[:sz]) if sz is not None else bytes(buf)

    def parse_entries(raw):
        out, lfn = {}, []
        for i in range(0, len(raw), 32):
            e = raw[i:i+32]
            if len(e) < 32 or e[0] == 0:
                break
            if e[0] == 0xe5:
                lfn = []
                continue
            attr = e[11]
            if attr == 0x0f:
                chars = e[1:11] + e[14:26] + e[28:32]
                lfn.insert(0, chars.decode("utf-16-le", errors="ignore").split("\x00")[0].rstrip("\uffff"))
                continue
            if attr & 0x08:
                lfn = []
                continue
            if lfn:
                name = "".join(lfn)
                lfn = []
            else:
                n = e[0:8].decode("ascii", errors="ignore").strip()
                ext = e[8:11].decode("ascii", errors="ignore").strip()
                name = f"{n}.{ext}" if ext else n
            clu = struct.unpack_from("<H", e, 26)[0]
            sz = struct.unpack_from("<I", e, 28)[0]
            out[name.lower()] = (name, clu, sz)
        return out

    f.seek(root_off)
    root = parse_entries(f.read(root_ent * 32))
    img = parse_entries(read_chain(root["image"][1]))
    segs = {}
    for k, (_, clu, sz) in img.items():
        if k.startswith("fp_qcom_v1.b"):
            segs[k] = read_chain(clu, sz)

header = segs["fp_qcom_v1.b00"]
assert header[:6] == b"\x7fELF\x02\x01"
phoff, = struct.unpack_from("<Q", header, 32)
phsize, phnum = struct.unpack_from("<HH", header, 54)
phdrs = [struct.unpack_from("<IIQQQQQQ", header, phoff + i * phsize) for i in range(phnum)]
extent = max([len(header)] + [p[2] + p[5] for p in phdrs if p[5]])
elf = bytearray(extent)
elf[:len(header)] = header
for i, (_, _, off, _, _, filesz, _, _) in enumerate(phdrs):
    if filesz == 0:
        continue
    seg = segs[f"fp_qcom_v1.b{i:02d}"]
    assert len(seg) == filesz
    elf[off:off + filesz] = seg
with open(out_elf, "wb") as out:
    out.write(elf)
PY
echo "716a3974a6d84fd7f6720068bff47bc92d004bb3b1f285cd011d162159eb68a7  $T/device/firmware/qfp/fp_qcom_v1.elf" | sha256sum -c --quiet

# Compile the AudioReach topology using Phonewave's shared macros.
m4 -I ${HERE:h:h:h}/services/audio/topology $HERE/../audio/Xiaomi-17.m4 > $T/Xiaomi-17.conf
alsatplg -c $T/Xiaomi-17.conf -o $T/device/firmware/qcom/kaanapali/Xiaomi-17-tplg.bin 2>/dev/null

# Build the voice call profile from the stock odm_a ACDB; the sound card loads
# it beside the topology at probe.
echo "edcb7e226a94e00411bcc2716f23e8b4c074df6817021ed4ed7a4457453ad844  $V/firmware/odm-audio/Mi_acdb_cal.acdb" | sha256sum -c --quiet
python3 ${HERE:h:h:h}/services/audio/voicegen/voiceprofile.py $HERE/../audio/voice.toml \
	$T/device/firmware/qcom/kaanapali/Xiaomi-17-voice.bin

${HERE:h:h:h}/image/boot-tail $OUT $T/device $T/tail.erofs

cd $V/boot
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/android-gki boot $TEMPLATE kernel-Image-$N boot-$NAME.img --tail $T/tail.erofs
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
