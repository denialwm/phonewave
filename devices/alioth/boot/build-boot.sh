#!/usr/bin/env bash
# Package an alioth Android boot image (header v2) for slot B:
#   Image.gz + alioth.dtb + phonewave early-userspace ramdisk.lz4 + EROFS boot tail.
#
# Usage:
#   build-boot.sh RELEASE_DIR OUTPUT_IMG [--firmware-dir DIR] [--dev-access] [--rescue]
#
# RELEASE_DIR follows linux-perpetua's release layout (artifacts/Image,
# artifacts/alioth.dtb, artifacts/kernel.config, artifacts/System.map,
# modules-root/, manifest.json).
set -euo pipefail

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PW=$(CDPATH= cd -- "$HERE/../../.." && pwd)

usage="usage: $0 RELEASE_DIR OUTPUT_IMG [--firmware-dir DIR] [--modem-bin-dir DIR] [--dev-access] [--rescue]"
RELEASE=${1:?$usage}
OUTPUT=${2:?$usage}
shift 2

FW_DIR=
MODEM_BIN_DIR=
INIT_FLAGS=(--ramdisk)
while [ $# -gt 0 ]; do
  case "$1" in
    --firmware-dir) FW_DIR=${2:?missing dir}; shift 2 ;;
    --modem-bin-dir) MODEM_BIN_DIR=${2:?missing dir}; shift 2 ;;
    --dev-access) INIT_FLAGS+=(--dev-access); shift ;;
    --rescue) INIT_FLAGS+=(--rescue); shift ;;
    *) echo "$usage" >&2; exit 2 ;;
  esac
done

[ -f "$RELEASE/manifest.json" ] || { echo "missing $RELEASE/manifest.json" >&2; exit 1; }
[ -f "$RELEASE/artifacts/Image" ] || { echo "missing $RELEASE/artifacts/Image" >&2; exit 1; }
[ -f "$RELEASE/artifacts/alioth.dtb" ] || { echo "missing $RELEASE/artifacts/alioth.dtb" >&2; exit 1; }

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

mkdir -p "$T/device"
cp -a "$HERE/tail/." "$T/device/"

if [ -n "$FW_DIR" ]; then
  [ -d "$FW_DIR" ] || { echo "missing firmware dir: $FW_DIR" >&2; exit 1; }
  mkdir -p "$T/device/firmware"
  cp -a "$FW_DIR/." "$T/device/firmware/"
fi

if [ -n "$MODEM_BIN_DIR" ]; then
  [ -d "$MODEM_BIN_DIR" ] || { echo "missing modem bin dir: $MODEM_BIN_DIR" >&2; exit 1; }
  mkdir -p "$T/device/alioth-modem"
  cp -a "$MODEM_BIN_DIR/." "$T/device/alioth-modem/"
fi

"$PW/image/boot-tail" "$RELEASE" "$T/device" "$T/tail.erofs"
# On an aarch64 host whose aarch64-linux-gnu-gcc lacks userspace headers,
# route image/init-boot's static builds through the native gcc.
if [ "$(uname -m)" = "aarch64" ] && [ -x /usr/bin/gcc ]; then
  mkdir -p "$T/bin"
  ln -sf /usr/bin/gcc "$T/bin/aarch64-linux-gnu-gcc"
  PATH="$T/bin:$PATH" "$PW/image/init-boot" "$T/ramdisk.lz4" "${INIT_FLAGS[@]}"
else
  "$PW/image/init-boot" "$T/ramdisk.lz4" "${INIT_FLAGS[@]}"
fi

gzip -9 -n -c "$RELEASE/artifacts/Image" > "$T/Image.gz"

CMDLINE="rdinit=/init panic=10 console=tty0 loglevel=7 fw_devlink.sync_state=timeout modprobe.blacklist=mhi_pci_generic"
mkbootimg \
  --header_version 2 \
  --pagesize 4096 \
  --base 0x00000000 \
  --kernel_offset 0x00008000 \
  --ramdisk_offset 0x01000000 \
  --tags_offset 0x00000100 \
  --dtb_offset 0x01f00000 \
  --os_version 11.0.0 \
  --os_patch_level 2021-12 \
  --cmdline "$CMDLINE" \
  --kernel "$T/Image.gz" \
  --ramdisk "$T/ramdisk.lz4" \
  --dtb "$RELEASE/artifacts/alioth.dtb" \
  --output "$T/boot.img"

cat "$T/tail.erofs" >> "$T/boot.img"

PART_LIMIT=$((192 * 1024 * 1024))
SIZE=$(stat -c %s "$T/boot.img")
if [ "$SIZE" -gt "$PART_LIMIT" ]; then
  echo "boot image $SIZE bytes exceeds 192 MiB boot_b partition" >&2
  exit 1
fi

# Verify header v2 payload hashes and EROFS tail magic at init's tail_offset.
python3 - "$T/boot.img" "$T/Image.gz" "$T/ramdisk.lz4" "$RELEASE/artifacts/alioth.dtb" "$T/tail.erofs" <<'PY'
import hashlib, pathlib, struct, subprocess, sys, tempfile

boot_p, kern_p, rd_p, dtb_p, tail_p = [pathlib.Path(a) for a in sys.argv[1:]]
data = boot_p.read_bytes()
assert data[:8] == b"ANDROID!", "bad magic"
ksize, _, rsize, _, ssize, _, _, pagesize, hvers = struct.unpack_from("<9I", data, 8)
assert hvers == 2 and pagesize == 4096, f"unexpected header v{hvers} page {pagesize}"
dtbo_size = struct.unpack_from("<I", data, 1632)[0]
dtb_size = struct.unpack_from("<I", data, 1648)[0]

def align(n):
    return (n + pagesize - 1) // pagesize * pagesize

tail_off = pagesize + align(ksize) + align(rsize) + align(ssize) + align(dtbo_size) + align(dtb_size)
erofs_magic = struct.unpack_from("<I", data, tail_off + 1024)[0]
assert erofs_magic == 0xE0F5E1E2, f"bad EROFS magic at {tail_off}: {erofs_magic:#x}"
assert data[tail_off:] == tail_p.read_bytes(), "tail payload mismatch"

with tempfile.TemporaryDirectory() as d:
    subprocess.run(["unpack_bootimg", "--boot_img", str(boot_p), "--out", d],
                   check=True, stdout=subprocess.DEVNULL)
    out = pathlib.Path(d)
    assert (out / "kernel").read_bytes() == kern_p.read_bytes(), "kernel mismatch"
    assert (out / "ramdisk").read_bytes() == rd_p.read_bytes(), "ramdisk mismatch"
    assert (out / "dtb").read_bytes() == dtb_p.read_bytes(), "dtb mismatch"

print(f"verified boot.img: size={len(data)} tail_offset={tail_off} sha256={hashlib.sha256(data).hexdigest()}")
PY

mkdir -p "$(dirname "$OUTPUT")"
mv "$T/boot.img" "$OUTPUT"
echo "wrote $OUTPUT ($SIZE bytes)"
