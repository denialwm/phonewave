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
echo "06dbe42eccb4ea14a53e7b34d1f509bc7b176776db89d3280adba44c4b8b3731  $template" | sha256sum --quiet -c -
(cd "$vendor" && sha256sum -c --quiet "$here/gpu.sha256")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
cp -a "$here/tail" "$device"
fw=$device/firmware
for file in a740_sqe.fw gmu_gen70200.bin; do
    install -Dm644 "$vendor/firmware/$file" "$fw/qcom/$file"
done
install -Dm644 "$vendor/firmware/a740_zap.mbn" "$fw/qcom/sm8550/Sony/yodo/a740_zap.mbn"

case ${PDX234_AUDIO:-0} in
    0) ;;
    1) "$here/../audio/stage" "$config" "$vendor" "$device" ;;
    *) echo "PDX234_AUDIO must be 0 or 1" >&2; exit 1 ;;
esac
"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
fsck.erofs "$work/tail.erofs"
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" \
    "$work/boot.img" --tail "$work/tail.erofs"
mkdir -p "$(dirname "$out")"
install -m600 "$work/boot.img" "$out"
