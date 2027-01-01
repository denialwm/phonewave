#!/usr/bin/env bash
# Package Xiaomi MIX Flip 2 (bixi, SM8750) kernel release, firmware tail,
# AudioReach topology, and boot image (android-gki header v4, no slot_b edits).
#
# Usage:
#   build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#
# Environment overrides:
#   PERPETUA_BUILD   build tree containing releases/devices-N-bixi (optional if RELEASE_DIR is set)
#   RELEASE_DIR      explicit kernel release directory (with manifest.json, artifacts/Image, modules-root/)
#   PHONEWAVE_VAULT  vault root holding bixi/{stock,firmware/tail,boot}
#   PHONEWAVE_KERNEL path to linux-perpetua tree containing devices/boot/android-gki
set -euo pipefail

N=${1:?usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]}
shift
NAME=$N
if [[ ${1:-} == --name ]]; then
  NAME=${2:?missing name after --name}
  shift 2
fi

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd -- "$HERE/../../.." && pwd)
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/bixi
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}

TEMPLATE=$V/stock/boot-template.img
OUT=${RELEASE_DIR:-$P/releases/devices-$N-bixi}

[[ -r $TEMPLATE ]] || { echo "missing stock boot template at $TEMPLATE" >&2; exit 1; }
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in $V/boot; choose a new --name" >&2; exit 1; }

if [[ -f $V/stock/SHA256SUMS ]]; then
  (cd "$V/stock" && sha256sum -c --quiet SHA256SUMS)
fi

if [[ ! -e $OUT/manifest.json ]]; then
  [[ -x $P/tools/devices-build ]] || { echo "missing $OUT/manifest.json and $P/tools/devices-build" >&2; exit 1; }
  "$P/tools/devices-build" bixi "$N" "$@"
fi
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/device/firmware"
cp -a "$HERE/tail/." "$T/device/"

FW_TAIL=$V/firmware/tail
[[ -d $FW_TAIL ]] || { echo "missing device firmware tail directory at $FW_TAIL" >&2; exit 1; }
if [[ -f $FW_TAIL/SHA256SUMS ]]; then
  (cd "$FW_TAIL" && sha256sum -c --quiet SHA256SUMS)
fi

# Copy required proprietary firmware from the unit's private vault into the tail's firmware/.
# Note: ADSP/CDSP/SOCCP come directly from the device's stock modem partition via tail/stock-firmware.conf.
copy_tree_if_present() {
  local sub=$1
  if [[ -e $FW_TAIL/$sub ]]; then
    (cd "$FW_TAIL" && find "$sub" -type f -print0 | cpio -0 -pdm --quiet "$T/device/firmware")
    return 0
  fi
  return 1
}

missing=0
for req in ath12k/WCN7860/hw2.0 qca qcom/gen80000_sqe.fw qcom/gen80000_gmu.bin qcom/gen80000_aqe.fw qcom/sm8750/bixi/gen80000_zap.mbn qcom/sm8750/bixi/vpu35_4v.mbn; do
  if ! copy_tree_if_present "$req"; then
    echo "missing required vault firmware: $FW_TAIL/$req" >&2
    missing=1
  fi
done
(( missing == 0 )) || exit 1

amss_bin=$T/device/firmware/ath12k/WCN7860/hw2.0/amss.bin
if [[ ! -f $amss_bin ]]; then
  echo "missing $FW_TAIL/ath12k/WCN7860/hw2.0/amss.bin (copy stock peach/amss20.bin)" >&2
  exit 1
fi
amss_size=$(stat -c%s "$amss_bin")
if (( amss_size == 7000128 )); then
  echo "error: ath12k/WCN7860/hw2.0/amss.bin is the 7,000,128-byte hw1.0 peach/amss.bin; copy stock peach/amss20.bin (6,930,496 bytes) instead" >&2
  exit 1
fi


# Build the AudioReach ADSP topology from ../audio/Xiaomi-MIX-Flip-2.m4
command -v m4 >/dev/null 2>&1 || { echo "m4 is required to preprocess Xiaomi-MIX-Flip-2.m4" >&2; exit 1; }
command -v alsatplg >/dev/null 2>&1 || { echo "alsatplg is required to compile Xiaomi-MIX-Flip-2-tplg.bin" >&2; exit 1; }

m4 -I "$REPO/services/audio/topology" "$HERE/../audio/Xiaomi-MIX-Flip-2.m4" > "$T/Xiaomi-MIX-Flip-2.conf"
mkdir -p "$T/device/firmware/qcom/sm8750"
rc=0
alsatplg -c "$T/Xiaomi-MIX-Flip-2.conf" -o "$T/device/firmware/qcom/sm8750/Xiaomi-MIX-Flip-2-tplg.bin" 2>"$T/alsatplg.err" || rc=$?
grep -vE "undefined (sink|source) widget/stream '(Secondary TDM0 Playback|VA_CODEC_DMA_TX_0 Capture)'" "$T/alsatplg.err" >&2 || true
(( rc == 0 )) || exit "$rc"

"$REPO/image/boot-tail" "$OUT" "$T/device" "$T/tail.erofs"

mkdir -p "$V/boot"
cd "$V/boot"
[[ -e kernel-Image-$N ]] || cp "$OUT/artifacts/Image" "kernel-Image-$N"
cmp -s "kernel-Image-$N" "$OUT/artifacts/Image" || { echo "kernel-Image-$N differs from release $N" >&2; exit 1; }
"$K/devices/boot/android-gki" boot "$TEMPLATE" "kernel-Image-$N" "boot-$NAME.img" --tail "$T/tail.erofs"
sha256sum "boot-$NAME.img" >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
