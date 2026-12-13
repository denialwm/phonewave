#!/usr/bin/env bash
# Build the Xiaomi 11T Pro's boot image: the kernel, the early userspace, then
# the filesystem image/boot-tail packs with the kernel's modules, the firmware
# that overrides linux-firmware's and tail/. The phone has no init_boot
# partition, so the ramdisk image/init-boot packs rides in boot, behind the
# kernel. devices/boot/android-gki in linux-perpetua writes the image from the
# phone's own boot image (Android boot header v3); no device access.
# Usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
#   RELEASE  a linux-perpetua-build release for vili (linux-perpetua's
#            devices/README, "Build output")
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
out=${2:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
shift 2
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/vili
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
# The phone's own boot image is the template of the header and AVB footer.
template=$vault/stock/boot.img
echo "ecd4432e0b71eacd67030f807603f569e976fcc60d18149a26059c2291cb84f4  $template" | sha256sum -c --quiet
[ "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["device"])' "$release/manifest.json")" = vili ] ||
  { echo "$release is not a vili release" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"
# The phone's non-public firmware (Adreno 660 microcode and zap shader, IPA,
# Iris VPU, WCN6855 hw1.1 Wi-Fi and Bluetooth firmware), laid out as the tail's
# firmware/. Without them GPU and wireless do not start: stop.
fw=$vault/firmware
[ -d "$fw/tail" ] || { echo "the device firmware is missing from $fw/tail" >&2; exit 1; }
(cd "$fw/tail" && sha256sum -c --quiet ../tail.sha256)
mkdir -p "$device/firmware"
cp -a "$fw/tail/." "$device/firmware/"

"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "$@"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" \
  --ramdisk "$work/ramdisk.lz4" --tail "$work/tail.erofs"
