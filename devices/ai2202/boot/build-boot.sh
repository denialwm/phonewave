#!/usr/bin/env bash
# Build the ASUS Zenfone 9 (ai2202) boot image: the kernel, the early
# userspace, then the filesystem image/boot-tail packs with the kernel's
# modules, the firmware the image does not carry and tail/. The phone has no
# init_boot partition, so the ramdisk image/init-boot packs rides in boot,
# behind the kernel. devices/boot/android-gki in linux-perpetua writes the
# image from the phone's stock boot image (dropping the v4 boot signature
# since b97de7693b03); no device access.
# Usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
#   RELEASE  a linux-perpetua-build release for ai2202 (linux-perpetua's
#            devices/README, "Build output")
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
out=${2:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
shift 2

here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/ai2202
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}

# The phone's stock boot image is the template of the header and AVB footer.
template=$vault/stock/boot.img
echo "78a9dd70f556c3e55564c0c8ebfefcd6fcf20eac28ff127b0fc9c8656adc1bf2  $template" | sha256sum -c --quiet
[ "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["device"])' "$release/manifest.json")" = ai2202 ] ||
  { echo "$release is not an ai2202 release" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"

# Vault firmware/tail (with SHA256SUMS): GPU SQE/GMU, WCN6856 BT NVM/patch
# and WCN6855 Wi-Fi firmware / board data.
fw=$vault/firmware
[ -d "$fw/tail" ] || { echo "ai2202 vault firmware is missing from $fw/tail" >&2; exit 1; }
(cd "$fw/tail" && sha256sum -c --quiet ../SHA256SUMS)
mkdir -p "$device/firmware"
cp -a "$fw/tail/." "$device/firmware/"

# AudioReach topology built from ../audio/topology/ASUS-AI2202.m4 with
# Phonewave's macros (services/audio/topology), at qcom/sm8475/ASUS-AI2202-tplg.bin
# (sc8280xp sm8475_priv_data driver_name="sm8475", card model="ASUS-AI2202").
# alsatplg reports the DAI widgets the kernel adds as undefined.
m4 -I "$top/services/audio/topology" "$here/../audio/topology/ASUS-AI2202.m4" > "$work/ASUS-AI2202.conf"
mkdir -p "$device/firmware/qcom/sm8475"
alsatplg -c "$work/ASUS-AI2202.conf" -o "$device/firmware/qcom/sm8475/ASUS-AI2202-tplg.bin" 2>/dev/null

"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "$@"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" \
  --ramdisk "$work/ramdisk.lz4" --tail "$work/tail.erofs"
