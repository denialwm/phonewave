#!/usr/bin/env bash
# Build the Xiaomi Pad 6 Pro's boot image from a linux-perpetua release: the
# kernel, the early userspace as boot's ramdisk, then the filesystem
# image/boot-tail packs with the kernel's modules, the firmware the image
# does not carry and boot/tail/. The tablet has no init_boot partition, so the
# ramdisk image/init-boot packs rides in boot, behind the kernel.
# devices/boot/android-gki in linux-perpetua writes the image from the
# tablet's own boot image, the stock v4 boot signature dropped since
# b97de7693b03; no device access.
# Usage: build-boot.sh N [--name NAME] [--dev-access] [--rescue] [BUILD-OPTIONS...]
#   (release <version>-devicesN-liuqin, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N; a name is used once).
#   --dev-access and --rescue go to image/init-boot, the rest to devices-build.
# PHONEWAVE_VAULT names the vault, PHONEWAVE_KERNEL the linux-perpetua source.
set -euo pipefail
N=${1:?usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]}
shift
NAME=$N
if [ "${1:-}" = --name ]; then
  NAME=${2:?name}
  shift 2
fi
INIT_BOOT=()
for arg in "$@"; do
  shift
  case $arg in
  --dev-access | --rescue) INIT_BOOT+=("$arg") ;;
  *) set -- "$@" "$arg" ;;
  esac
done
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/liuqin
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
OUT=$P/releases/devices-$N-liuqin
TEMPLATE=$V/stock/boot.img
# Vault images are never rewritten: a name is used once.
[ ! -e "$V/boot/boot-$NAME.img" ] ||
  { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1; }
# The tablet's own boot image is the template of the v4 header and AVB footer.
echo "2a87be6a26289697c77e0f63650b88f589a0072c21cb8ea7391febdab67315a8  $TEMPLATE" | sha256sum -c --quiet
[ -e "$OUT/manifest.json" ] || "$P/tools/devices-build" liuqin "$N" "$@"
rel=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")
grep -qx 'CONFIG_BUILTIN_DTB_NAME="qcom/sm8475-xiaomi-liuqin"' "$OUT/artifacts/kernel.config" ||
  { echo "$OUT is not a liuqin release" >&2; exit 1; }
for tool in m4 alsatplg mkfs.erofs avbtool unpack_bootimg aarch64-linux-gnu-gcc; do
  command -v "$tool" >/dev/null || { echo "$tool is missing" >&2; exit 1; }
done
# The non-stock firmware closure the image does not carry is in the vault:
# Adreno 730 SQE/GMU/zap, Novatek NT36532 touch firmware, WCN6855
# Wi-Fi/Bluetooth, Iris VPU, regulatory database and the four Cirrus CS35L41
# protection tunings. The SM8475 ADSP, CDSP and SLPI images come from the
# tablet's stock modem partition through boot/tail/stock-firmware.conf, not
# from the vault tail. Per-unit calibration and the fingerprint TA (fpcliu)
# never belong here: persist and the stock modem partition hold them.
fw=$V/firmware/tail
[ -d "$fw" ] || { echo "the firmware is missing from $fw" >&2; exit 1; }
(cd "$fw" && sha256sum -c --quiet ../SHA256SUMS)
for private in $(cd "$fw" && find . -type f \( -name 'fpcliu.*' -o -name 'crus_calr.bin' -o -name 'cs35l41-liuqin-*-calr.bin' \) -print); do
  echo "per-unit firmware must not enter the vault tail: $private" >&2
  exit 1
done
if [ -d "$fw/qcom/sm8475/liuqin" ]; then
  for stock in $(cd "$fw" && find qcom/sm8475/liuqin -type f \( -name 'adsp.*' -o -name 'cdsp.*' -o -name 'slpi.*' \) -print); do
    echo "stock DSP firmware belongs to the modem partition, not the vault tail: $stock" >&2
    exit 1
  done
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
device=$work/device
mkdir "$device"
cp -a "$here/tail/." "$device/"
mkdir -p "$device/firmware"
cp -a "$fw/." "$device/firmware/"
# Build the speakers' topology from ../audio/liuqin-speakers.m4 with
# Phonewave's AudioReach macros (services/audio/topology); the legacy TDM
# sink module id is selected for this board. The two DAI widgets the kernel
# adds are reported as undefined by alsatplg; any
# other diagnostic is an error.
m4 -I "$top/services/audio/topology" "$here/../audio/liuqin-speakers.m4" > "$work/liuqin.conf"
python3 - "$work/liuqin.conf" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
old = 'AR_TKN_U32_MODULE_ID "0x0700117C"'
new = 'AR_TKN_U32_MODULE_ID "0x0700100E"'
count = s.count(old)
assert count == 1, f'expected one {old}, found {count}'
open(p, 'w').write(s.replace(old, new, 1))
PY
mkdir -p "$device/firmware/qcom/sm8450"
if ! alsatplg -c "$work/liuqin.conf" -o "$device/firmware/qcom/sm8450/Xiaomi-Pad-6-Pro-tplg.bin" 2>"$work/alsatplg.err"; then
  cat "$work/alsatplg.err" >&2
  exit 1
fi
grep -vE "undefined (sink|source) widget/stream '(Tertiary TDM0 Playback|TX_CODEC_DMA_TX_3 Capture)'" "$work/alsatplg.err" > "$work/alsatplg.unexpected" || true
if [ -s "$work/alsatplg.unexpected" ]; then
  cat "$work/alsatplg.err" >&2
  exit 1
fi
[ "$(sha256sum "$device/firmware/qcom/sm8450/Xiaomi-Pad-6-Pro-tplg.bin" | cut -d' ' -f1)" = \
  4a63353fc3a2da13d76a655533dda58fe7360a0de1fdc4fefc1393fb2a6e1b6c ] ||
  { echo 'the audio topology differs from the tested one' >&2; exit 1; }

"$top/image/boot-tail" "$OUT" "$device" "$work/tail.erofs"
"$top/image/init-boot" "$work/ramdisk.lz4" --ramdisk "${INIT_BOOT[@]}"
mkdir -p "$V/boot"
out=$V/boot/boot-$NAME.img
"$K/devices/boot/android-gki" boot "$TEMPLATE" "$OUT/artifacts/Image" "$out" \
  --ramdisk "$work/ramdisk.lz4" --tail "$work/tail.erofs"
(cd "$V/boot" && sha256sum "boot-$NAME.img" >> SHA256SUMS)
echo "built boot-$NAME.img ($rel)"
