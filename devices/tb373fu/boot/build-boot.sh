#!/bin/zsh
# Build the Lenovo Idea Tab Pro's own build of linux-perpetua and its boot
# image: the legacy-LZ4 kernel, then the erofs filesystem image/boot-tail packs
# with its modules, device firmware and the units in tail/. The early userspace
# is the shared init_boot image of image/init-boot; no device access.
# Usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-tb373fu, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu -o pipefail
N=${1:?number}
shift
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/tb373fu
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=${0:A:h}
# Reference boot_b image is the template of the v4 header and AVB properties,
# signed with the vault's test key.
TEMPLATE=$V/backups/slot_b/boot_b.img
KEY=$V/signing/avb-test-rsa2048.pem
OUT=$P/releases/devices-$N-tb373fu
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
[[ -e $OUT/manifest.json ]] || $P/tools/devices-build tb373fu $N "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)
! grep -qi warning $OUT/build.log || { echo "warnings in $OUT/build.log" >&2; exit 1 }
$K/devices/handoff/test $OUT/artifacts/tb373fu.dtb $V/survey/bootloader-fdt.dtb \
	0x40010000 0x42700000 >/dev/null || { echo "the handoff test does not boot the built-in tree" >&2; exit 1 }

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
mkdir $T/device
[[ ! -d $HERE/tail ]] || cp -a $HERE/tail/. $T/device/
# Touchscreen firmware (Novatek NT36532), Wi-Fi NVRAM, and Panthor CSF firmware.
F=$V/firmware
(cd $F && sha256sum -c --quiet SHA256SUMS)
install -Dm644 -t $T/device/firmware $F/novatek_ts_fw_tm.bin
install -Dm644 -t $T/device/firmware/mediatek $F/mediatek/tb373fu-wifi-nvram.bin
install -Dm644 -t $T/device/firmware/arm/mali/arch11.8 $F/arm/mali/arch11.8/mali_csffw.bin
${HERE:h:h:h}/image/boot-tail $OUT $T/device $T/tail.erofs

mkdir -p $V/boot
cd $V/boot
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/mediatek-lk $TEMPLATE kernel-Image-$N $KEY boot-$NAME.img --tail $T/tail.erofs
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
