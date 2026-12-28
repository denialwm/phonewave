#!/usr/bin/env bash
# Build Realme GT2 Pro (ferrari)'s boot image: the kernel, the early userspace
# ramdisk (no init_boot partition on RMX3301), and the EROFS boot tail with
# kernel modules, stock/vault firmware, AudioReach topology, and tail/.
#
# Usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
#   RELEASE  a linux-perpetua release folder for ferrari
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
out=${2:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
shift 2

here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/ferrari
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}

template=$vault/stock/boot.img
[ -f "$template" ] || { echo "stock boot template missing: $template" >&2; exit 1; }
[ "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["device"])' "$release/manifest.json")" = ferrari ] ||
  { echo "$release is not a ferrari release" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"

fw=$vault/firmware
[ -d "$fw/tail" ] || { echo "vault firmware missing: $fw/tail" >&2; exit 1; }
if [ -f "$fw/SHA256SUMS" ]; then
  (cd "$fw/tail" && sha256sum -c --quiet ../SHA256SUMS)
fi
mkdir -p "$device/firmware"
cp -a "$fw/tail/." "$device/firmware/"
for f in stock-firmware.conf stock-firmware.sha256; do
  [ -f "$fw/$f" ] && install -m 644 "$fw/$f" "$device/$f"
done

# Compile AudioReach topology from devices/ferrari/audio/Realme-GT2-Pro.m4.
m4 -I "$top/services/audio/topology" "$here/../audio/Realme-GT2-Pro.m4" > "$work/Realme-GT2-Pro.conf"
mkdir -p "$device/firmware/qcom/sm8450"
alsatplg -c "$work/Realme-GT2-Pro.conf" -o "$device/firmware/qcom/sm8450/Realme-GT2-Pro-tplg.bin" 2>/dev/null

"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "$@"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" \
  --ramdisk "$work/ramdisk.lz4" --tail "$work/tail.erofs"
