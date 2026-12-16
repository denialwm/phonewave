#!/bin/zsh
# Build the Moto G42's boot images from a linux-perpetua-build release:
# boot, the kernel, then the filesystem image/boot-tail packs with its
# modules, the firmware that overrides linux-firmware's and tail/; and
# vendor_boot, the early userspace as its ramdisk. The Moto G42 has no
# init_boot partition, so the ramdisk is the one of an init_boot image of
# image/init-boot, the one a release ships beside its userdata.img; no
# device access.
# Usage: build-boot.sh N INIT_BOOT [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-hawao, built unless it exists; writes the
#   vault's boot/boot-NAME.img and boot/vendor_boot-NAME.img, NAME
#   defaulting to N; a name is used once)
set -eu -o pipefail
N=${1:?usage: build-boot.sh N INIT_BOOT [--name NAME]}
INIT_BOOT=${2:?usage: build-boot.sh N INIT_BOOT [--name NAME]}
INIT_BOOT=${INIT_BOOT:A}
shift 2
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
HERE=${0:A:h}
ROOT=${HERE:h:h:h}
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
OUT=$P/releases/devices-$N-hawao
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/hawao
# The 96 MiB boot_a the phone booted, read back (header version 3, no
# ramdisk), with an unsigned AVB footer: the template of the header and
# footer, checked against the vault's stock/SHA256SUMS.
TEMPLATE=$V/stock/boot.img
# The vendor_boot_a read back from the phone: its header and device tree.
VENDOR_TEMPLATE=$V/stock/vendor_boot.img
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img && ! -e $V/boot/vendor_boot-$NAME.img ]] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
(cd $V/stock && sha256sum -c --quiet SHA256SUMS)
(cd $V/firmware/tail && sha256sum -c --quiet SHA256SUMS)
for tool in avbtool mkbootimg unpack_bootimg mkfs.erofs; do
	command -v $tool > /dev/null || { echo "$tool is missing" >&2; exit 1 }
done

[[ -e $OUT/manifest.json ]] || $P/tools/devices-build hawao $N "$@"
grep -qx 'CONFIG_BUILTIN_DTB_NAME="qcom/sm6225-motorola-hawao"' $OUT/artifacts/kernel.config ||
	{ echo "$OUT is not a hawao release" >&2; exit 1 }
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
unpack_bootimg --boot_img $INIT_BOOT --out $T/init_boot > /dev/null
[[ -s $T/init_boot/ramdisk ]] || { echo "$INIT_BOOT holds no ramdisk" >&2; exit 1 }
mkdir $T/device
cp -a $HERE/tail/. $T/device/
# The WCN3988's Bluetooth patch and NVMs (bt_firmware), the AW88261 parameters and the
# SQE microcode (vendor firmware), the ath10k board data (modem image/) and
# ath10k's firmware-5.bin (linux-firmware's: the image has no
# linux-firmware), laid out as the tail's firmware/. The ADSP, CDSP, modem, zap, IPA and WLAN
# images stay in the modem partition: tail/stock-firmware.conf binds them.
mkdir $T/device/firmware
(cd $V/firmware/tail && find . -type f ! -name SHA256SUMS -print0 | cpio -0 -pdm --quiet $T/device/firmware)
$ROOT/image/boot-tail $OUT $T/device $T/tail.erofs

# The early userspace goes in vendor_boot, as on the phones launched with
# Android 12 and a version 3 header: the vendor_boot_a read back from the
# phone keeps its header and its device tree, the "qcom,khaje" one the
# bootloader picks and hands over, and gets this ramdisk in place of its
# own. Its command line loses the postmarketOS install's parameters.
unpack_bootimg --boot_img $VENDOR_TEMPLATE --out $T/vendor_boot --format mkbootimg -0 > $T/vendor_boot.args
args=("${(@0)"$(< $T/vendor_boot.args)"}")
[[ -n ${args[-1]} ]] || args[-1]=()
for ((i = 1; i <= $#args; i++)); do
	case ${args[i]} in
		--vendor_ramdisk) args[i+1]=$T/init_boot/ramdisk ;;
		--vendor_cmdline) args[i+1]=${(j: :)${${(z)args[i+1]}:#pmos_*}} ;;
	esac
done
mkbootimg "${args[@]}" --vendor_boot $T/vendor_boot.img
unpack_bootimg --boot_img $T/vendor_boot.img --out $T/vendor_boot-check > /dev/null
cmp -s $T/vendor_boot-check/dtb $T/vendor_boot/dtb || { echo "vendor_boot lost its device tree" >&2; exit 1 }
cmp -s $T/vendor_boot-check/vendor_ramdisk $T/init_boot/ramdisk || { echo "vendor_boot lost the ramdisk" >&2; exit 1 }

mkdir -p $V/boot
cd $V/boot
# The kernel as the template's, uncompressed, then the tail, in the page
# after it, where image/initramfs/init looks for it.
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/android-gki boot $TEMPLATE kernel-Image-$N $T/boot.img \
	--tail $T/tail.erofs > /dev/null
mv $T/boot.img boot-$NAME.img
mv $T/vendor_boot.img vendor_boot-$NAME.img
sha256sum boot-$NAME.img vendor_boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img and vendor_boot-$NAME.img ($REL)"
