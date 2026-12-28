#!/usr/bin/env bash
# Build the Edge 40 Pro's boot image: the kernel, then the filesystem
# image/boot-tail packs with the kernel's modules, the speakers' audio
# topology and tail/. The boot userspace is the init_boot every phone shares
# (image/init-boot), which goes to init_boot_b on its own.
# devices/boot/android-gki in linux-perpetua writes the image from the
# phone's stock boot image; no device access.
# Usage: build-boot.sh RELEASE OUTPUT
#   RELEASE  a linux-perpetua-build release for rtwo (linux-perpetua's
#            devices/README, "Build output")
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT}
out=${2:?usage: build-boot.sh RELEASE OUTPUT}
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/rtwo
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
# The stock boot image (boot_b, W1TRS36H.56-13-1-4) is the template of the
# header and AVB footer.
template=$vault/stock/boot.img
echo "895f2b29d47e005fb97130332f8f83bdbc9998c0f257d91c6601af9a35c3c232  $template" | sha256sum -c --quiet
grep -qx 'CONFIG_BUILTIN_DTB_NAME="qcom/sm8550-motorola-rtwo"' "$release/artifacts/kernel.config" ||
  { echo "$release is not an rtwo release" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"
# The image carries no linux-firmware: the tail holds every file the phone
# needs beyond its own partitions. The vault's firmware/tail, checked against
# its SHA256SUMS and laid out as the tail's firmware/: the GPU microcode
# (modem_b's a740_sqe.fw and gmu_gen70200.bin), and linux-firmware's generic
# WCN7850 Wi-Fi (ath12k) and Bluetooth files. Without the microcode the GPU
# does not start and neither does Denial. The zap shader comes from modem_b
# through stock-firmware.conf.
(cd "$vault/firmware/tail" && sha256sum -c --quiet SHA256SUMS)
mkdir -p "$device/firmware"
(cd "$vault/firmware/tail" && find . -type f ! -name SHA256SUMS -print0 |
  cpio -0 -pdm --quiet "$device/firmware")
# The WCN7850's board id is not programmed on every phone: one reports 255,
# which no entry of the generic board-2.bin names, so ath12k found no board
# data. Motorola's own (modem_b's kiwi/bdwlan.elf.rtwo.*) is made for
# Android's firmware: linux-firmware's amss.bin crashes while it loads. As
# on the 12R, board id 255 gets the data of Qualcomm's reference board 270,
# added to the generic board-2.bin under rtwo's name.
python3 - "$device/firmware/ath12k/WCN7850/hw2.0/board-2.bin" <<'PY'
import struct, sys
path = sys.argv[1]
pre = 'bus=pci,vendor=17cb,device=1107,subsystem-vendor=17cb,'
src = (pre + 'subsystem-device=3378,qmi-chip-id=2,qmi-board-id=270').encode()
dst = (pre + 'subsystem-device=1107,qmi-chip-id=2,qmi-board-id=255').encode()
pad = lambda b: b + bytes(-len(b) % 4)
ie = lambda kind, body: struct.pack('<II', kind, len(body)) + pad(body)
d = open(path, 'rb').read()
assert d.startswith(b'QCA-ATH12K-BOARD\0')
o = len(pad(b'QCA-ATH12K-BOARD\0'))
names, data = set(), None
while o < len(d):
    kind, n = struct.unpack_from('<II', d, o)
    body, p, here, blob = d[o + 8:o + 8 + n], 0, [], None
    while p < len(body):
        sub, m = struct.unpack_from('<II', body, p)
        here.append(body[p + 8:p + 8 + m]) if sub == 0 else None
        blob = body[p + 8:p + 8 + m] if sub == 1 else blob
        p += 8 + (m + 3) // 4 * 4
    if kind == 0:
        names.update(here)
        data = blob if src in here else data
    o += 8 + (n + 3) // 4 * 4
assert data and data[:4] == b'\x7fELF' and dst not in names
open(path, 'wb').write(d + ie(0, ie(0, dst) + ie(1, data)))
PY
#
# The speakers' topology, built from ../audio/topology/Motorola-Edge40Pro.m4
# with Phonewave's AudioReach macros (services/audio/topology), at the name the sound card
# asks for; the sound card does not start without it. The two WSA883x
# amplifiers have no speaker protection: the stream gain is capped at unity
# in the macros, and the UCM profile keeps the amplifiers under the kernel's
# caps. alsatplg reports the DAI widgets the kernel adds as undefined.
m4 -I "$top/services/audio/topology" "$here/../audio/topology/Motorola-Edge40Pro.m4" > "$work/Motorola-Edge40Pro.conf"
mkdir -p "$device/firmware/qcom/sm8550"
alsatplg -c "$work/Motorola-Edge40Pro.conf" -o "$device/firmware/qcom/sm8550/Motorola-Edge40Pro-tplg.bin" 2>/dev/null
# The voice call profile, made from the stock ACDB as audio/voice.toml says;
# the card reads it when it probes, beside the topology.
python3 "$top/services/audio/voicegen/voiceprofile.py" "$here/../audio/voice.toml" \
  "$device/firmware/qcom/sm8550/Motorola-Edge40Pro-voice.bin"
# The fingerprint sensor's trusted app, goodixfp64, signed and split in
# modem_b's image/; assembled whole, as the Goodix worker loads it.
python3 "$top/services/fingerprint/goodix/build.py" --assemble-only \
  --firmware "$vault/firmware/modem_b/image" --output "$work/goodix" >/dev/null
echo "d531a9e791eaf9fdbb8e5517237c035ec742763ed111f4a086de83a54b147451  $work/goodix/goodixfp64.elf" | sha256sum -c --quiet
install -Dm644 "$work/goodix/goodixfp64.elf" "$device/firmware/goodix/goodixfp64.elf"
"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" --tail "$work/tail.erofs"
