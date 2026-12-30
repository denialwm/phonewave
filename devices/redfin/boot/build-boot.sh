#!/bin/sh
# Build the Pixel 5's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware the image does not carry and tail/. The boot userspace is the
# legacy-lz4 ramdisk image/init-boot writes for a phone that keeps it in
# boot; no device access.
# Usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-redfin, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu
N=${1:?number}
shift
NAME=$N
if [ "${1:-}" = --name ]; then
	NAME=${2:?name}
	shift 2
fi
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/redfin
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# The stock factory boot image of the tested release (UP1A.231105.001.B2) is
# the template of the version 3 header, the AVB footer and the kernel LZ4
# frame; vendor_boot and dtbo stay stock.
TEMPLATE=$V/stock/boot.img
OUT=$P/releases/devices-$N-redfin
# Vault images are never rewritten: a name is used once.
[ ! -e "$V/boot/boot-$NAME.img" ] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1; }
[ -e "$TEMPLATE" ] || { echo "$TEMPLATE is missing" >&2; exit 1; }
(cd "$V/stock" && sha256sum -c --quiet SHA256SUMS)
[ -e "$OUT/manifest.json" ] || $P/tools/devices-build redfin "$N" "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir "$T/device"
[ ! -d "$HERE/tail" ] || cp -a "$HERE/tail/." "$T/device/"
# The ADSP, the WLAN firmware the modem boots, the audio and Bluetooth
# firmware, and the GPU's microcode and zap shader live in vendor_a inside
# super, where no early mount reaches. The vault holds the phone's own
# copies and their hashes; the boot tail puts them where the kernel,
# ath10k, tqftpserv and the IPA driver look. The modem's own files do not
# come through here: they stay in the booted slot's modem partition and
# image/stock-firmware binds them over firmware/qcom/sm7250/google/redfin/modem.
VENDOR_FW=$V/firmware/tail
[ -d "$VENDOR_FW" ] || { echo "$VENDOR_FW is missing" >&2; exit 1; }
(cd "$VENDOR_FW" && sha256sum -c --quiet SHA256SUMS)
FW=$T/device/firmware
ADSP=$FW/qcom/sm7250/google/redfin/adsp
ATH=$FW/ath10k/WCN3990/hw1.0
mkdir -p "$ADSP" "$ATH/redfin" "$FW/qca" "$FW/qcom/sm7250/google/redfin"
install -m644 "$VENDOR_FW/adsp.mdt" "$VENDOR_FW"/adsp.b* "$ADSP/"
# tqftpserv scans every remoteproc's firmware folder, so the WLAN firmware
# the modem asks for is found beside the ADSP's files.
install -m644 "$VENDOR_FW/wlanmdsp.mbn" "$ADSP/wlanmdsp.mbn"
install -m644 "$VENDOR_FW/wlanmdsp.mbn" "$ADSP/wlanmdsp.otaupdate"
install -m644 "$VENDOR_FW/bdwlan-redfin.bin" "$ADSP/bdwlan.bin"
# The RT5514/RT5514P requests its DSP blobs by bare name.
install -m644 "$VENDOR_FW"/rt5514_dsp_fw*.bin \
	"$VENDOR_FW"/rt5514p_dsp_fw*.bin "$FW/"
# The WCN3990 patch and NVM, the phone's own copies from vendor.
install -m644 "$VENDOR_FW/crbtfw32.tlv" "$VENDOR_FW/crnv32.bin" \
	"$VENDOR_FW/crnv32u.bin" "$FW/qca/"
# The image carries no linux-firmware, so the tail holds every file the
# kernel asks for. The GPU's microcode and the board's zap shader: without
# them the GPU does not start and Denial has no screen.
mkdir -p "$FW/qcom"
install -m644 "$VENDOR_FW/a650_sqe.fw" "$VENDOR_FW/a650_gmu.bin" \
	"$VENDOR_FW/a620_zap.mdt" "$VENDOR_FW"/a620_zap.b0? "$FW/qcom/"
# The IPA's GSI firmware, which the IPA driver loads itself; without it the
# driver does not probe.
install -m644 "$VENDOR_FW/ipa_fws.mdt" "$VENDOR_FW/ipa_fws.elf" \
	"$VENDOR_FW"/ipa_fws.b0? "$FW/qcom/sm7250/google/redfin/"
# The FPC1020's trusted application, which the fingerprint driver loads at
# runtime and the helper reads from the same file in the tail.
install -m644 "$VENDOR_FW/fpctzappfingerprint.mbn" \
	"$FW/qcom/sm7250/google/redfin/fpctzappfingerprint.mbn"
# ath10k's firmware, the API-5 descriptor of the firmware the modem runs.
install -m644 "$VENDOR_FW/firmware-5.bin" "$ATH/firmware-5.bin"
# ath10k's board file, built from the phone's own calibration, under the
# board name the device tree sets. ath10k asks for hw1.0/redfin/<file> first
# and falls back to hw1.0/<file>, where firmware-5.bin is.
python3 - "$VENDOR_FW/bdwlan-redfin.bin" "$ATH/redfin/board-2.bin" <<'PY'
import struct
import sys

src, out = sys.argv[1], sys.argv[2]
data = open(src, "rb").read()


def pad4(blob):
    return blob + b"\0" * (-len(blob) % 4)


def ie(kind, value):
    return struct.pack("<II", kind, len(value)) + pad4(value)


blob = pad4(b"QCA-ATH10K-BOARD\0")
name = b"bus=snoc,qmi-board-id=ff"
blob += ie(0, ie(0, name) + ie(1, data))
open(out, "wb").write(blob)
PY
install -m644 "$VENDOR_FW/bdwlan-redfin.bin" "$ATH/redfin/board.bin"
# The CS35L41 speaker protection firmware and tunings, which the codec asks
# for by bare name; wm_adsp lowercases the requested name, so alias the
# stock's case-mixed files.
install -m644 "$VENDOR_FW"/cs35l41-*.wmfw "$VENDOR_FW"/cs35l41-*.bin \
	"$VENDOR_FW"/R-cs35l41-*.bin "$FW/"
for f in "$FW"/cs35l41-*.bin "$FW"/cs35l41-*.wmfw "$FW"/R-cs35l41-*.bin; do
	[ -e "$f" ] || continue
	base=${f##*/}
	lower=$(printf '%s' "$base" | tr 'A-Z' 'a-z')
	[ "$lower" = "$base" ] || ln -sf "$base" "$FW/$lower"
done
# Regulatory database: keep the stock copy beside the tail's firmware.
install -m644 "$VENDOR_FW/regulatory.db" "$VENDOR_FW/regulatory.db.p7s" "$FW/"
"$HERE/../../../image/boot-tail" "$OUT" "$T/device" "$T/tail.erofs"
# The phone keeps its ramdisk in boot, so the shared early userspace is
# written as the legacy-lz4 ramdisk image/boot-tail does not carry.
"$HERE/../../../image/init-boot" "$T/ramdisk.lz4" --ramdisk

mkdir -p "$V/boot"
cd "$V/boot"
[ -e "kernel-Image-$N" ] || cp "$OUT/artifacts/Image" "kernel-Image-$N"
cmp -s "kernel-Image-$N" "$OUT/artifacts/Image" ||
	{ echo "kernel-Image-$N differs from release $N" >&2; exit 1; }
# A version 3 boot image: the kernel, the generic ramdisk after it and the
# tail after the ramdisk. vendor_boot and dtbo stay stock.
"$K/devices/boot/android-gki" boot "$TEMPLATE" "kernel-Image-$N" \
	"boot-$NAME.img" --ramdisk "$T/ramdisk.lz4" --tail "$T/tail.erofs"
sha256sum "boot-$NAME.img" >>SHA256SUMS
echo "built boot-$NAME.img ($REL)"
