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
# The GPU's microcode, a740_sqe.fw and gmu_gen70200.bin from modem_b's image
# folder in the vault (the same bytes as linux-firmware's): the image carries
# no linux-firmware, and without them the GPU does not start and neither does
# Denial. Checked against the tested release's hashes. The zap shader comes
# from modem_b through stock-firmware.conf.
for f in a740_sqe.fw gmu_gen70200.bin; do
  grep -x "[0-9a-f]\{64\}  $f" "$here/tail/stock-firmware.sha256" |
    sed "s|  $f\$|  $vault/firmware/$f|" | sha256sum -c --quiet
  install -Dm644 -t "$device/firmware/qcom" "$vault/firmware/$f"
done
#
# The speakers' topology, built from ../audio/topology/Motorola-Edge40Pro.m4
# with the audioreach-topology macros beside it, at the name the sound card
# asks for; the sound card does not start without it. The two WSA883x
# amplifiers have no speaker protection: the stream gain is capped at unity
# in the macros, and the UCM profile keeps the amplifiers under the kernel's
# caps. alsatplg reports the DAI widgets the kernel adds as undefined.
(cd "$here/../audio/topology" && m4 -I . Motorola-Edge40Pro.m4) > "$work/Motorola-Edge40Pro.conf"
mkdir -p "$device/firmware/qcom/sm8550"
alsatplg -c "$work/Motorola-Edge40Pro.conf" -o "$device/firmware/qcom/sm8550/Motorola-Edge40Pro-tplg.bin" 2>/dev/null
"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
mkdir -p "$(dirname "$out")"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$out" --tail "$work/tail.erofs"
