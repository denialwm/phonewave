#!/bin/sh
# Build the Realme 6 Pro (rmx2061, SM7125) boot image: the kernel, the early
# userspace ramdisk unpacked from INIT_BOOT, and the small compressed erofs
# tail packed by image/boot-tail. Vendor firmware stays in the phone's stock
# partitions (modem, super/vendor, super/odm, bluetooth) and is bind-mounted
# at boot by tail/stock-firmware.conf so the image fits inside the 64 MiB
# boot partition.
#
# Pass --dtb so Oplus ABL boots our mainline DTB directly (matching on
# qcom,msm-id / oppo,dtsi_no = 19721) and fdt-handoff uses fdt_handoff_own_tree(),
# avoiding stock0's overlapping hyp_region/removed_region carveouts.
#
# Flashing: ALWAYS `fastboot flash boot boot-NAME.img && fastboot reboot`.
# NEVER use `fastboot boot` or `fastboot continue` on RMX2061.
#
# Usage: build-boot.sh N INIT_BOOT [--name NAME] [BUILD-OPTIONS...]
set -eu
N=${1:?usage: build-boot.sh N INIT_BOOT [--name NAME]}
INIT_BOOT=${2:?usage: build-boot.sh N INIT_BOOT [--name NAME]}
INIT_BOOT=$(CDPATH= cd -- "$(dirname -- "$INIT_BOOT")" && pwd)/$(basename -- "$INIT_BOOT")
shift 2
NAME=$N
if [ "${1:-}" = --name ]; then
	NAME=${2:?name}
	shift 2
fi

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$HERE/../../.." && pwd)
P=${PERPETUA_BUILD:?set PERPETUA_BUILD to the linux-perpetua-build directory}
K=${PHONEWAVE_KERNEL:?set PHONEWAVE_KERNEL to the linux-perpetua checkout}
V=${PHONEWAVE_VAULT:?set PHONEWAVE_VAULT to the device vault}/rmx2061
OUT=$P/releases/devices-$N-rmx2061

# Android header-v2 gzip template from the phone's stock boot.img.
if [ -e "$V/boot.img" ]; then
	TEMPLATE=$V/boot.img
	TEMPLATE_DIR=$V
elif [ -e "$V/stock/boot.img" ]; then
	TEMPLATE=$V/stock/boot.img
	TEMPLATE_DIR=$V/stock
else
	echo "missing template boot.img at $V/boot.img or $V/stock/boot.img" >&2
	exit 1
fi
# Verify the stock template against the vault's checksums when present.
if [ -f "$TEMPLATE_DIR/SHA256SUMS" ]; then
	(cd "$TEMPLATE_DIR" && sha256sum -c --quiet SHA256SUMS)
fi

# Vault images are never rewritten: a name is used once.
[ ! -e "$V/boot/boot-$NAME.img" ] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1; }
for tool in unpack_bootimg mkfs.erofs python3; do
	command -v "$tool" >/dev/null || { echo "$tool is missing" >&2; exit 1; }
done

[ -e "$OUT/manifest.json" ] || "$P/tools/devices-build" rmx2061 "$N" "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

unpack_bootimg --boot_img "$INIT_BOOT" --out "$T/init_boot" >/dev/null
[ -s "$T/init_boot/ramdisk" ] || { echo "$INIT_BOOT holds no ramdisk" >&2; exit 1; }

mkdir "$T/device"
cp -a "$HERE/tail/." "$T/device/"

# Only tiny non-partition overrides (e.g. ath10k firmware-5.bin / board-2.bin)
# belong in tail/firmware/; large DSP/modem/vendor blobs stay in the stock
# partitions bound by tail/stock-firmware.conf.
if [ -d "$V/firmware/tail" ]; then
	if [ -f "$V/firmware/tail/SHA256SUMS" ]; then
		(cd "$V/firmware/tail" && sha256sum -c --quiet SHA256SUMS)
	fi
	mkdir -p "$T/device/firmware"
	(cd "$V/firmware/tail" && find . -type f ! -name SHA256SUMS -print0 | cpio -0 -pdm --quiet "$T/device/firmware")
fi

# The image carries no linux-firmware, so the tail holds the ath10k files
# the WCN3990 asks for. firmware-5.bin is ath10k's 60-byte API-5 descriptor;
# board-2.bin carries the phone's own calibration from the modem partition's
# bdwlan.bin (or a bdwlan.b* variant) under the board id ath10k reports
# (0xff), and board.bin keeps the API-1 fallback.
FW=$T/device/firmware
ATH=$FW/ath10k/WCN3990/hw1.0
mkdir -p "$ATH"
python3 - "$ATH/firmware-5.bin" <<'PY'
import struct
import sys

data = b"QCA-ATH10K\0" + bytes([0x77]) + struct.pack(
    "<12I", 1, 4, 0x5bbee4a4, 2, 3, 0x770c0040, 5, 4, 4, 6, 4, 3)
assert len(data) == 60
open(sys.argv[1], "wb").write(data)
PY
BDWLAN=$V/firmware/modem/bdwlan.bin
if [ ! -f "$BDWLAN" ]; then
	BDWLAN=
	for f in "$V"/firmware/modem/bdwlan.b*; do
		[ -f "$f" ] || continue
		BDWLAN=$f
		break
	done
	[ -n "$BDWLAN" ] ||
		{ echo "missing $V/firmware/modem/bdwlan.bin or bdwlan.b*" >&2; exit 1; }
fi
python3 - "$BDWLAN" "$ATH/board-2.bin" <<'PY'
import struct
import sys

src, out = sys.argv[1], sys.argv[2]
data = open(src, "rb").read()


def pad4(blob):
    return blob + b"\0" * (-len(blob) % 4)


def ie(kind, value):
    return struct.pack("<II", kind, len(value)) + pad4(value)


blob = pad4(b"QCA-ATH10K-BOARD\0")
name = b"bus=snoc,qmi-board-id=ff"
blob += ie(0, ie(0, name) + ie(1, data))
open(out, "wb").write(blob)
PY
install -m644 "$BDWLAN" "$ATH/board.bin"

# NT36672C JDI touchscreen firmware: strip the 0x50-byte Oplus "FwUp" header
# from odm's FW_NT36672C_NF_JDI.img (payload is 0x22000 = 139264 bytes).
# Placed at top-level firmware/ so stock-firmware's overlay over
# qcom/sm7125/realme/rmx2061/ does not shadow it.
TP_SRC=$V/firmware/odm/firmware/tp/19721/FW_NT36672C_NF_JDI.img
if [ -f "$TP_SRC" ]; then
	dd if="$TP_SRC" of="$FW/novatek_nt36672c_jdi_fw.bin" \
		bs=1 skip=80 count=139264 status=none
fi

# Goodix GF3626 QSEE TA fallback: on phones whose odm partition was wiped
# prior to DenialOS, keep goodixfp.{mdt,b*} in top-level firmware/goodixfp/
# so gf3626-qsee-worker can load it without shadowing stock-firmware's
# qcom/sm7125/realme/rmx2061/ overlay.
if [ -f "$V/firmware/odm/vendor/firmware/goodixfp.mdt" ]; then
	mkdir -p "$FW/goodixfp"
	cp -a "$V/firmware/odm/vendor/firmware"/goodixfp.* "$FW/goodixfp/"
fi

"$ROOT/image/boot-tail" "$OUT" "$T/device" "$T/tail.erofs"

mkdir -p "$V/boot"
cd "$V/boot"
[ -e "kernel-Image-$N" ] || cp "$OUT/artifacts/Image" "kernel-Image-$N"
cmp -s "kernel-Image-$N" "$OUT/artifacts/Image" ||
	{ echo "kernel-Image-$N differs from release $N" >&2; exit 1; }

# Pass the -@ loader DTB so Oplus ABL matches qcom,msm-id / oppo,dtsi_no=19721
# and applies any dtbo overlay referencing <&soc>; fdt-handoff then switches
# to the built-in sm7125-realme-rmx2061.dtb and prepends its /chosen/bootargs.
LOADER_DTB=$OUT/artifacts/rmx2061-loader.dtb
[ -e "$LOADER_DTB" ] ||
	{ echo "missing $LOADER_DTB" >&2; exit 1; }
"$K/devices/boot/android-v2" "$TEMPLATE" "kernel-Image-$N" \
	"$T/init_boot/ramdisk" "$T/boot.img" \
	--dtb "$LOADER_DTB" \
	--tail "$T/tail.erofs"

# Guard the 64 MiB boot partition limit (67108864 bytes).
SIZE=$(stat -c %s "$T/boot.img")
if [ "$SIZE" -gt 67108864 ]; then
	echo "boot-$NAME.img ($SIZE bytes) exceeds 64 MiB boot partition limit" >&2
	exit 1
fi

mv "$T/boot.img" "boot-$NAME.img"
sha256sum "boot-$NAME.img" >>SHA256SUMS
echo "built boot-$NAME.img ($REL, $SIZE bytes)"
