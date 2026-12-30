#!/bin/sh
# Build the Pixel 5a's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware the image does not carry and tail/. The boot userspace is
# the legacy-lz4 ramdisk image/init-boot writes for a phone that keeps it in
# boot; no device access.
# Usage: build-boot.sh N [--name NAME] [--dev-access] [--rescue] [BUILD-OPTIONS...]
#   (release <version>-devicesN-barbet, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N). --dev-access and
#   --rescue go to image/init-boot, the rest to devices-build.
set -eu
N=${1:?number}
shift
NAME=$N
if [ "${1:-}" = --name ]; then
	NAME=${2:?name}
	shift 2
fi
# init-boot's own options, wherever they stand; the rest stay in "$@".
INIT_BOOT=
for arg; do
	shift
	case $arg in
	--dev-access | --rescue) INIT_BOOT="$INIT_BOOT $arg" ;;
	*) set -- "$@" "$arg" ;;
	esac
done
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/barbet
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# The verified working image is the template of the version 2 header, the
# AVB footer and the DTB placement.
TEMPLATE=$V/backups/boot_b.img
# Google's device tree, from the tested release's vendor_boot.
STOCK_DTB=$V/backups/stock.dtb
OUT=$P/releases/devices-$N-barbet
# Vault images are never rewritten: a name is used once.
[ ! -e "$V/boot/boot-$NAME.img" ] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1; }
[ -e "$TEMPLATE" ] || { echo "$TEMPLATE is missing" >&2; exit 1; }
echo "6ba711544adafd979ba9bd5e251c00ebe76220c2f593b5fab6371e8bbf0b59ff  $STOCK_DTB" |
	sha256sum -c --quiet || { echo "$STOCK_DTB is not the tested release's tree" >&2; exit 1; }
[ -e "$OUT/manifest.json" ] || $P/tools/devices-build barbet "$N" "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir "$T/device"
[ ! -d "$HERE/tail" ] || cp -a "$HERE/tail/." "$T/device/"
# The ADSP, the WLAN firmware the modem boots, and the audio and Bluetooth
# firmware live in vendor_a inside super, where no early mount reaches. The
# vault holds the phone's own copies and their hashes; the boot tail puts them
# where the kernel and tqftpserv look. The modem's own files do not come
# through here: they stay in the booted slot's modem partition and
# image/stock-firmware binds them over firmware/qcom/sm7250/google/barbet/modem.
VENDOR_FW=$V/firmware/tail
[ -d "$VENDOR_FW" ] || { echo "$VENDOR_FW is missing" >&2; exit 1; }
(cd "$VENDOR_FW" && sha256sum -c --quiet SHA256SUMS)
FW=$T/device/firmware
ADSP=$FW/qcom/sm7250/google/barbet/adsp
ATH=$FW/ath10k/WCN3990/hw1.0
CDSP=$FW/qcom/sm7250/google/barbet/cdsp
FPC=$FW/qcom/sm7250/google/barbet
mkdir -p "$ADSP" "$CDSP" "$ATH/barbet" "$FW/qca" "$FPC"
install -m644 "$VENDOR_FW/adsp.mdt" "$VENDOR_FW"/adsp.b* "$ADSP/"
# The compute DSP, which phone.conf's remoteproc-start= starts.
install -m644 "$VENDOR_FW/cdsp.mdt" "$VENDOR_FW"/cdsp.b* "$CDSP/"
# tqftpserv scans every remoteproc's firmware folder, so the WLAN firmware
# the modem asks for is found beside the ADSP's files.
install -m644 "$VENDOR_FW/wlanmdsp.mbn" "$ADSP/wlanmdsp.mbn"
install -m644 "$VENDOR_FW/wlanmdsp.mbn" "$ADSP/wlanmdsp.otaupdate"
install -m644 "$VENDOR_FW/bdwlan-barbet.bin" "$ADSP/bdwlan.bin"
# The modem's carrier configurations (MCFG) and their digests, which it reads
# as /readonly/vendor/mbn/. tqftpserv looks for them in an mbn directory beside
# a remoteproc's firmware (tqftpserv-modem-configuration.patch); the modem's
# own folder is its bound partition, so they go beside the ADSP's files.
(cd "$VENDOR_FW" && find mbn -type f) | while read -r f; do
	install -Dm644 "$VENDOR_FW/$f" "$ADSP/$f"
done
# The FPC1020's trusted application, which the fingerprint driver loads at
# runtime and the helper reads from the same file in the tail.
install -m644 "$VENDOR_FW/fpctzappfingerprint.mbn" "$FPC/fpctzappfingerprint.mbn"
# The RT5514P requests its DSP blobs by bare name.
install -m644 "$VENDOR_FW"/rt5514p_dsp_fw*.bin "$FW/"
# The WCN3990 patch and NVM.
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
	"$VENDOR_FW"/ipa_fws.b0? "$FW/qcom/sm7250/google/barbet/"
# The video codec's firmware, which venus loads by the name the device tree
# gives it.
install -m644 "$VENDOR_FW/venus.mdt" "$VENDOR_FW"/venus.b0? \
	"$FW/qcom/sm7250/google/barbet/"
# ath10k's firmware, the API-5 descriptor of the firmware the modem runs.
install -m644 "$VENDOR_FW/firmware-5.bin" "$ATH/firmware-5.bin"
# ath10k's board file, built from the phone's own calibration, under the
# board name the device tree sets. ath10k asks for hw1.0/barbet/<file> first
# and falls back to hw1.0/<file>, where firmware-5.bin is.
python3 - "$VENDOR_FW/bdwlan-barbet.bin" "$ATH/barbet/board-2.bin" <<'PY'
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
install -m644 "$VENDOR_FW/bdwlan-barbet.bin" "$ATH/barbet/board.bin"
"$HERE/../../../image/boot-tail" "$OUT" "$T/device" "$T/tail.erofs"
# The phone keeps its ramdisk in boot, so the shared early userspace is
# written as the legacy-lz4 ramdisk image/boot-tail does not carry.
# shellcheck disable=SC2086 # init-boot's options, split on purpose
"$HERE/../../../image/init-boot" "$T/ramdisk.lz4" --ramdisk $INIT_BOOT

mkdir -p "$V/boot"
cd "$V/boot"
[ -e "kernel-Image-$N" ] || cp "$OUT/artifacts/Image" "kernel-Image-$N"
cmp -s "kernel-Image-$N" "$OUT/artifacts/Image" ||
	{ echo "kernel-Image-$N differs from release $N" >&2; exit 1; }
# The bootloader applies the phone's dtbo to the DTB, and only Google's own
# tree takes that overlay: with ours it falls back to fastboot. So the image
# carries Google's tree, and the kernel replaces it with the Barbet tree built
# into it (fdt-handoff). The tail follows the DTB, where image/initramfs/init
# looks for it.
"$K/devices/boot/android-v2" "$TEMPLATE" "kernel-Image-$N" "$T/ramdisk.lz4" \
	"boot-$NAME.img" --dtb "$STOCK_DTB" --tail "$T/tail.erofs"
sha256sum "boot-$NAME.img" >>SHA256SUMS
echo "built boot-$NAME.img ($REL)"
