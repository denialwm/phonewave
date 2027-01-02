#!/usr/bin/env bash
# Build the Phone (1)'s boot image: the kernel, the early userspace, then the
# filesystem image/boot-tail packs with the kernel's modules, the firmware the
# image does not carry and tail/. The phone has no init_boot partition, so the
# ramdisk rides in boot, as on pong. No device access.
# Usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
#   RELEASE  a linux-perpetua release folder for spacewar (devices/README.md)
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
out=${2:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
shift 2
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/spacewar
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
# The phone's own boot image is the template of the header and AVB footer.
template=$vault/stock/boot.img
echo "2ca4d3b476dcfdd5143233bd4ddf4491b57b521325cec2b6db35bdcad0d7ccfc  $template" | sha256sum -c --quiet
grep -q '"release"' "$release/manifest.json"
# Firmware from the phone's vendor partition, laid out as the tail's firmware/.
# Without it the GPU does not start: stop.
fw=$vault/firmware
[ -d "$fw/tail" ] || { echo "the firmware is missing from $fw/tail" >&2; exit 1; }
(cd "$fw/tail" && sha256sum -c --quiet ../SHA256SUMS)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir -p "$device/firmware"
cp -a "$here/tail/." "$device/"
cp -a "$fw/tail/." "$device/firmware/"
# Leave the video codec's drivers out: starting an encode is reported to reset
# this phone (linux-perpetua #186). Recording then encodes in software.
mkdir "$work/release"
cp -a "$release/." "$work/release/"
modules=$work/release/modules-root
name=$(ls "$modules/lib/modules")
find "$modules" \( -name 'qcom-iris.ko*' -o -name 'venus-*.ko*' \) -delete
depmod -b "$modules" -F "$release/artifacts/System.map" "$name"

"$top/image/boot-tail" "$work/release" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "$@"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" \
  --ramdisk "$work/ramdisk.lz4" --tail "$work/tail.erofs"
