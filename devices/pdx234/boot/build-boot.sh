#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Assemble an XQ-DQ72 boot image on the host. No installation or flashing.
set -euo pipefail
umask 022
release=${1:?usage: build-boot.sh RELEASE OUTPUT}
out=${2:?usage: build-boot.sh RELEASE OUTPUT}
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
kernel=${PHONEWAVE_KERNEL:?set PHONEWAVE_KERNEL to the pdx234 kernel checkout}
vault=${PHONEWAVE_VAULT:?set PHONEWAVE_VAULT to the private inputs directory}/pdx234
template=$vault/stock/boot.img
vendor=$vault/snapshot/files/vendor
config=$release/artifacts/kernel.config
[[ ! -e $out && ! -L $out ]] || { echo "Output already exists" >&2; exit 1; }
grep -Fxq 'CONFIG_BUILTIN_DTB_NAME="qcom/sm8550-sony-xperia-yodo-pdx234"' "$config" ||
    { echo "Expected a pdx234 kernel" >&2; exit 1; }
# The stock modem mount covers yodo/. Sony's zap shader is on vendor.
grep '^CONFIG_EXTRA_FIRMWARE=' "$config" | grep -Fq 'qcom/sm8550/Sony/yodo/a740_zap.mbn' ||
    { echo "Build the Sony GPU zap shader into the kernel" >&2; exit 1; }
echo "06dbe42eccb4ea14a53e7b34d1f509bc7b176776db89d3280adba44c4b8b3731  $template" | sha256sum --quiet -c -
(cd "$vendor/firmware_mnt/image" && sha256sum -c --quiet "$here/tail/stock-firmware.sha256")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
cp -a "$here/tail" "$device"
fw=$device/firmware
python3 "$here/firmware.py" "$vendor" "$fw"
python3 "$kernel/devices/pdx234/extract-camera.py" "$vault/stock/libcammw.so" "$fw"

m4 -I "$top/services/audio/topology" "$here/../audio/Xperia-PDX234.m4" > "$work/card.conf"
alsatplg -c "$work/card.conf" -o "$fw/qcom/sm8550/Xperia-PDX234-tplg.bin"
(cd "$fw" && sha256sum -c --quiet "$here/generated.sha256")
audio=$top/services/audio/pdx234
install -m644 "$audio"/{speaker-cal.py,speaker-limit,pdx234-speaker-limit.service} "$device/libexec/"
install -m755 "$audio/install-limit" "$device/libexec/"
camera=$top/services/camera/pdx234
"${CROSS_COMPILE:-aarch64-linux-gnu-}gcc" -Wall -Wextra -Werror -O2 -static \
    "$camera/shutter.c" -o "$device/libexec/shutter"
install -m755 "$camera/open-camera" "$device/libexec/"

# Optional features need additional private inputs or a matching module build.
read -r -a features <<< "${PDX234_FEATURES:-}"
declare -A used=()
tail_options=()
for feature in "${features[@]}"; do
    case $feature in
        dap|fingerprint|nfc|modem) ;;
        *) echo "Unknown pdx234 feature: $feature" >&2; exit 1 ;;
    esac
    [[ ! -v used[$feature] ]] || { echo "Duplicate feature: $feature" >&2; exit 1; }
    used[$feature]=yes
    case $feature in
        dap) "$audio/dap/build" "$vault/dap" "$device" ;;
        fingerprint) "$top/services/fingerprint/egis/build" "$vault/fingerprint" "$device" ;;
        nfc) "$here/../nfc/build" "$release" "$device" ;;
        modem)
            "$here/../modem/build" "$vault/modem" "$device" "$config" "$vendor/firmware_mnt/image"
            tail_options+=(--lzma)
            ;;
    esac
done

# UFF rejects writable artifact paths, including parents from a group-writable checkout.
find "$device" \( -type d -o -type f \) -exec chmod go-w {} +
"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs" "${tail_options[@]}"
fsck.erofs "$work/tail.erofs"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" \
    "$work/boot.img" --tail "$work/tail.erofs"
mkdir -p "$(dirname "$out")"
install -m600 "$work/boot.img" "$out"
