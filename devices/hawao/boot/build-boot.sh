#!/bin/zsh
# Build the Moto G42's boot image from a linux-perpetua-build release: the
# kernel, then the early userspace as boot's ramdisk, then the filesystem
# image/boot-tail packs with its modules, the firmware that overrides
# linux-firmware's and tail/. The Moto G42 has no init_boot partition, so the
# ramdisk is the one of an init_boot image of image/init-boot. vendor_boot
# stays stock: ABL loads its ramdisk followed by boot's, so phonewave's /init
# is the one that runs, with Motorola's command line and device tree. No
# device access.
# Usage: build-boot.sh N INIT_BOOT [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-hawao, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N; a name is used once)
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
# The stock factory package's 96 MiB boot.img (header version 3, an unsigned
# AVB footer): the template of the header and footer, checked against the
# vault's stock/SHA256SUMS. Its ramdisk gives way to phonewave's.
TEMPLATE=$V/stock/boot.img
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] ||
	{ echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
(cd $V/stock && sha256sum -c --quiet SHA256SUMS)
(cd $V/firmware/tail && sha256sum -c --quiet SHA256SUMS)
for tool in avbtool unpack_bootimg mkfs.erofs; do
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

mkdir -p $V/boot
cd $V/boot
# The kernel as the template's, uncompressed, the ramdisk in the page after
# it, then the tail, in the page after the ramdisk, where image/initramfs/init
# finds it from the header's sizes.
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/android-gki boot $TEMPLATE kernel-Image-$N $T/boot.img \
	--ramdisk $T/init_boot/ramdisk --tail $T/tail.erofs > /dev/null
mv $T/boot.img boot-$NAME.img
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
