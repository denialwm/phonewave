#!/bin/sh
# Build the Pixel 3's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware the image does not carry and tail/. The boot userspace is the
# early userspace image/init-boot writes; it stays in boot, as the phone has
# no init_boot partition.
#
# Work in progress: the tail/firmware set below mirrors the tree used during
# bring-up, and a few dmail/phone.conf values still need checking on the
# phone before this is the shipped flow.
#
# Usage: build-boot.sh N [--name NAME] [--dev-access] [--rescue] [BUILD-OPTIONS...]
#   (release <version>-devicesN-blueline, built unless it exists; writes the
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
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/blueline
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# The verified working image is the template of the version 2 header, the
# AVB footer and the DTB placement: the phone's own factory boot.img.
TEMPLATE=$V/backups/boot_a.img
OUT=$P/releases/devices-$N-blueline
# Vault images are never rewritten: a name is used once.
[ ! -e "$V/boot/boot-$NAME.img" ] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1; }
[ -e "$TEMPLATE" ] || { echo "$TEMPLATE is missing" >&2; exit 1; }
echo "5c1ce19e814e2f198baa877a7351306079272fe67e13404e31f3bab213bb506e  $TEMPLATE" |
	sha256sum -c --quiet || { echo "$TEMPLATE is not the factory SP1A.210812.016.C2 boot image" >&2; exit 1; }
[ -e "$OUT/manifest.json" ] || $P/tools/devices-build blueline "$N" "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir "$T/device"
[ ! -d "$HERE/tail" ] || cp -a "$HERE/tail/." "$T/device/"
# The GPU microcode and zap shader, the ADSP/CDSP and SLPI firmware, the
# WLAN firmware the modem boots through tqftpserv, the audio/Bluetooth
# firmware and the CS40L20 haptic firmware live in vendor_a inside super or
# in partitions no early mount reaches. The vault holds the phone's own
# copies and their hashes; the boot tail puts them where the kernel and
# tqftpserv look.
FW_SRC=$V/firmware/tail
[ -d "$FW_SRC" ] || { echo "$FW_SRC is missing" >&2; exit 1; }
(cd "$FW_SRC" && sha256sum -c --quiet SHA256SUMS)
cp -a "$FW_SRC/firmware" "$T/device/firmware"
"$HERE/../../../image/boot-tail" "$OUT" "$T/device" "$T/tail.erofs"
# The phone keeps its ramdisk in boot, so the shared early userspace is
# written as the ramdisk image/boot-tail does not carry.
# shellcheck disable=SC2086 # init-boot's options, split on purpose
"$HERE/../../../image/init-boot" "$T/ramdisk.lz4" --ramdisk $INIT_BOOT

mkdir -p "$V/boot"
cd "$V/boot"
[ -e "kernel-Image-$N" ] || cp "$OUT/artifacts/Image" "kernel-Image-$N"
cmp -s "kernel-Image-$N" "$OUT/artifacts/Image" ||
	{ echo "kernel-Image-$N differs from release $N" >&2; exit 1; }
# The Pixel 3 bootloader applies its own blueline dtbo and copies the dtbo
# root model/compatible onto the tree it passes. The image carries the
# kernel's own DTB; fdt-handoff recognises the bootloader's tree from that
# copied compatible and the androidboot.hardware=blueline word.
"$K/devices/boot/android-v2" "$TEMPLATE" "kernel-Image-$N" "$T/ramdisk.lz4" \
	"boot-$NAME.img" --dtb "$OUT/artifacts/blueline.dtb" --tail "$T/tail.erofs"
sha256sum "boot-$NAME.img" >>SHA256SUMS
echo "built boot-$NAME.img ($REL)"
