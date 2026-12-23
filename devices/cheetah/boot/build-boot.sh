#!/usr/bin/env bash
# Pack the Google Pixel 7 Pro (cheetah) boot and vendor_kernel_boot images:
#   boot.img                v4 header, legacy LZ4 Image + EROFS tail (modules,
#                           firmware, steinerd/usf/, denial/, fingerprint/)
#   vendor_kernel_boot.img  v4 header, Phonewave initramfs + vendor identity DTB
#
# Usage: build-boot.sh RELEASE OUT_DIR [INIT-BOOT-OPTIONS...]
#   RELEASE  a linux-perpetua-build release directory for cheetah
#   OUT_DIR  destination directory for boot-cheetah.img and
#            vendor_kernel_boot-cheetah.img
set -euo pipefail

release=${1:?usage: build-boot.sh RELEASE OUT_DIR [INIT-BOOT-OPTIONS...]}
out_dir=${2:?usage: build-boot.sh RELEASE OUT_DIR [INIT-BOOT-OPTIONS...]}
shift 2

here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/cheetah
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}

template=$vault/stock/boot.img
vendor_dtb=$vault/stock/vendor_kernel_boot.dtb
fw=$vault/firmware/tail
sensors=$vault/sensors

[ -s "$template" ] || { echo "missing stock boot template at $template" >&2; exit 1; }
[ -s "$vendor_dtb" ] || { echo "missing stock vendor DTB at $vendor_dtb" >&2; exit 1; }
[ -d "$fw" ] || { echo "missing firmware tree at $fw" >&2; exit 1; }
[ -d "$sensors" ] || { echo "missing sensor registry tree at $sensors" >&2; exit 1; }
[ "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["device"])' "$release/manifest.json")" = cheetah ] ||
  { echo "$release is not a cheetah release" >&2; exit 1; }

vendor_dts=$(dtc -I dtb -O dts "$vendor_dtb" 2>/dev/null || true)
case $vendor_dts in
*'google,GS201 Cheetah'*) ;;
*) echo "$vendor_dtb lacks the \"google,GS201 Cheetah\" handoff identity" >&2; exit 1 ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"
(cd "$fw" && sha256sum -c --quiet ../SHA256SUMS)
mkdir -p "$device/firmware"
cp -a "$fw/." "$device/firmware/"
if grep -Eq '^CONFIG_VIDEO_GS201_CSIS=[ym]$' "$release/artifacts/kernel.config"; then
  "$here/camera-data" "$device/firmware/google/gs201-camera" "$device/braun/s5kgn1.toml"
fi
(cd "$sensors" && sha256sum -c --quiet ../sensors.SHA256SUMS)
mkdir -p "$device/steinerd/usf"
(cd "$sensors" && find cheetah_dvt.reg append/motion_state.reg -type f -print0 | cpio -0 -pdm --quiet "$device/steinerd/usf")

"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "$@"

mkdir -p "$out_dir"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" \
  "$out_dir/boot-cheetah.img" --lz4 --tail "$work/tail.erofs"

mkbootimg --header_version 4 --pagesize 2048 \
  --vendor_ramdisk "$work/ramdisk.lz4" \
  --dtb "$vendor_dtb" \
  --vendor_cmdline '' \
  --vendor_boot "$out_dir/vendor_kernel_boot-cheetah.img"

sha256sum "$out_dir/boot-cheetah.img" "$out_dir/vendor_kernel_boot-cheetah.img"
