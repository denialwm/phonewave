#!/usr/bin/env bash
# LE2120 uses an Android v3 boot image with the generic ramdisk after the
# kernel. Pack a private tail over a shared root without accessing the phone.
# Usage: build-boot.sh N [INIT-BOOT-OPTIONS...]
#        build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
#        build-boot.sh --installed RELEASE MOBILE_DIRECTORY OUTPUT
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
export PHONEWAVE_VAULT=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}
export PHONEWAVE_KERNEL=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
vault=$(realpath -m "$PHONEWAVE_VAULT/lemonadep")
kernel=$PHONEWAVE_KERNEL
build=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
mobile=
n=
verify=(--shared)
if [[ ${1:-} == --installed ]]; then
  [[ $# == 4 ]] || { echo 'Expected --installed RELEASE MOBILE_DIRECTORY OUTPUT' >&2; exit 2; }
  release=$(realpath "$2")
  mobile=$(realpath "$3")
  out=$4
  verify=()
  shift 4
elif [[ ${1:-} =~ ^[1-9][0-9]*$ ]]; then
  n=$1
  shift
  release=$build/releases/devices-$n-lemonadep
  out=$vault/boot/boot-$n.img
  verify+=("$n")
elif [[ $# -ge 2 && -d $1 ]]; then
  release=$(realpath "$1")
  out=$2
  shift 2
else
  echo 'usage: build-boot.sh N or build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]' >&2
  exit 2
fi
[[ ! -e $out && ! -L $out ]] || { echo "Output exists: $out" >&2; exit 1; }
out=$(realpath -m "$out")
for arg in "$@"; do
  case "$arg" in
    --dev-access|--rescue) ;;
    *) echo "Unknown init-boot option: $arg" >&2; exit 2 ;;
  esac
done
template=$vault/stock/boot.img
echo "3020b367375ab3bf7933406d4ce531ba5d32bc423cfef37d3c6dae46c9dc1563  $template" | sha256sum -c --quiet
avbtool verify_image --image "$template"
if [[ -n $mobile ]]; then
  # Reproduce the installed 2026.12.20 ramdisk and userspace ABI.
  (
    cd "$mobile"
    sha256sum -c <<'SUMS'
0ddacba4928ccb7b0d6cfd12dd2b625e1975f86a3e2758effd6ec0572068df70  init_boot.img
e61bfbfef5e4caf778d7dc6c3a1614851079cbc64a78743bc37773fb57ce10eb  userdata.img
SUMS
  )
elif [[ -n $n && ! -e $release/manifest.json ]]; then
  if [[ -x $build/tools/devices-build ]]; then
    "$build/tools/devices-build" lemonadep "$n"
  else
    PERPETUA_BUILD=$build "$here/build-release.sh" "$n"
  fi
fi
python3 "$here/verify-release.py" "$release" "${verify[@]}"
[[ $(fdtget -ts "$release/artifacts/lemonadep.dtb" /chosen/fdt-handoff keep-bootargs) == androidboot.slot_suffix= ]]
(
  cd "$vault"
  for input in SHA256SUMS.firmware SHA256SUMS.sensors rtc-offset; do
    awk -v f="$input" '$2 == f {print}' SHA256SUMS | sha256sum -c --quiet
  done
)
(cd "$vault/firmware" && sha256sum -c --quiet ../SHA256SUMS.firmware)
mkdir -p "$(dirname "$out")"
work=$(mktemp -d "$(dirname "$out")/.lemonadep-XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [[ -n $mobile ]]; then
  unpack_bootimg --boot_img "$mobile/init_boot.img" --out "$work/init" >"$work/header"
  [[ ! -s $work/init/kernel && -s $work/init/ramdisk ]]
  ramdisk=$work/init/ramdisk
else
  ramdisk=$work/ramdisk.lz4
  "$top/image/init-boot" "$ramdisk" --ramdisk "$@"
fi
lz4 -dc "$ramdisk" | cpio --quiet -it >"$work/files"
for path in init bin/fastboot bin/busybox; do grep -qxF "$path" "$work/files"; done

device=$work/device
mkdir -m 755 "$device"
"$here/stage-overlay.sh" tail "$device"
# Current shared images get Braun, steinerd and UCM from packages.
if [[ -n $mobile ]]; then
  "$here/stage-installed.sh" "$mobile" "$device"
fi
while read -r hash file; do
  [[ $hash =~ ^[a-f0-9]{64}$ && $file =~ ^\./[A-Za-z0-9._/-]+$ && $file != *..* ]]
  case $file in
    ./qcom/*|./qca/*|./ath11k/*) ;;
    *) echo "Unexpected firmware input: $file" >&2; exit 1 ;;
  esac
  install -Dm644 "$vault/firmware/$file" "$device/firmware/$file"
done <"$vault/SHA256SUMS.firmware"
(
  cd "$device/firmware/qcom/sm8350"
  awk '{print $3 "  " $4}' "$here/mpss.index" | sha256sum -c --quiet
  profiles=$(find modem_pr -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum)
  [[ ${profiles%% *} == 233f22bd5ccf4f617c578fb98c349f499534dffb37d6158c50f40d9bdeab444e ]] ||
    { echo 'Incomplete F.23 modem profiles' >&2; exit 1; }
)
test -s "$device/dmail/device.toml"

# Keep private sensor files in an archive: boot-tail normalises EROFS times,
# while the SLPI compares the JSON mtimes with the registry on every boot.
"$here/../tools/stage-sensors.py" --ramdisk "$vault" "$work/hexagonrpcd"
find "$work/hexagonrpcd" ! -name '*.json' -exec touch -d @0 {} +
tar -C "$work" --numeric-owner --owner=0 --group=0 --sort=name -cf "$device/sensors.tar" hexagonrpcd
install -m600 "$vault/rtc-offset" "$device/rtc-offset"
# Walkable module and unit directories, including when built with umask 077.
find "$device" -type d -exec chmod 755 {} +
umask 022
"$top/image/boot-tail" "$release" "$device" "$work/tail.erofs"
fsck.erofs "$work/tail.erofs"
umask 077
"$kernel/devices/boot/android-gki" boot "$template" "$release/artifacts/Image" "$work/boot.img" \
  --ramdisk "$ramdisk" --tail "$work/tail.erofs"
ln -T "$work/boot.img" "$out"
sha256sum "$out"
