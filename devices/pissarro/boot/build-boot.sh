#!/bin/zsh
# Build the Xiaomi Redmi Note 11 Pro+ 5G's own build of linux-perpetua and its
# boot image: gzip-compressed kernel, the shared early userspace as its
# ramdisk, the stock DTB table kept for LK, and after them the erofs tail
# image/boot-tail packs with modules, units, and hardware configs.
# Vendor firmware is NOT packed here: tail/libexec/stock-firmware mounts it
# read-only from the phone's own super (vendor_<slot>) and nvdata partitions.
#
# Usage: build-boot.sh N INIT_BOOT [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-pissarro, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu -o pipefail
N=${1:?number}
INIT_BOOT=${2:?init_boot image}
shift 2
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/pissarro
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=${0:A:h}
# Stock V816.0.15.0.TKTEUXM boot_b image, template of the v2 header, stock DTB
# table, and AVB parameters, checked against stock-backup/SHA256SUMS.
TEMPLATE=$V/stock-backup/boot_b.img
OUT=$P/releases/devices-$N-pissarro
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
(cd $V/stock-backup && sha256sum -c --quiet SHA256SUMS)
[[ -e $OUT/manifest.json ]] || $P/tools/devices-build pissarro $N "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
unpack_bootimg --boot_img $INIT_BOOT --out $T/init_boot > /dev/null
[[ -s $T/init_boot/ramdisk ]] || { echo "$INIT_BOOT holds no ramdisk" >&2; exit 1 }
mkdir $T/device
cp -a $HERE/tail/. $T/device/
# Empty mountpoints for libexec/stock-firmware's read-only firmware overlays.
mkdir -p $T/device/firmware/mediatek $T/device/firmware/cirrus
${HERE:h:h:h}/image/boot-tail $OUT $T/device $T/tail.erofs

mkdir -p $V/boot
cd $V/boot
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
# Keep the template's stock DTB table (no --dtb): LK expects its MT6877 DT
# table and the kernel replaces it at runtime via ARM64_FDT_HANDOFF.
$K/devices/boot/android-v2 $TEMPLATE kernel-Image-$N $T/init_boot/ramdisk \
	$T/boot.img --tail $T/tail.erofs > /dev/null
mv $T/boot.img boot-$NAME.img
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
