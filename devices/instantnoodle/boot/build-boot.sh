#!/usr/bin/env bash
# Build the OnePlus 8's boot image. ABL reads its multi-DTB from the stock
# boot image. Linux uses the board tree embedded in the kernel.
# Usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]
set -euo pipefail
release=${1:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
out=${2:?usage: build-boot.sh RELEASE OUTPUT [INIT-BOOT-OPTIONS...]}
shift 2
here=$(cd "$(dirname "$0")" && pwd)
top=$here/../../..
vault=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/instantnoodle
kernel=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
template=$vault/stock/boot.img
fw=$vault/firmware
[ ! -e "$out" ] && [ ! -L "$out" ] || { echo "$out exists" >&2; exit 1; }
[ "$(fdtget "$release/artifacts/instantnoodle.dtb" / compatible | cut -d' ' -f1)" = oneplus,instantnoodle ] ||
  { echo "$release is not an instantnoodle release" >&2; exit 1; }
[ "$(stat -c %s "$template")" = 100663296 ] || { echo "unexpected boot partition size" >&2; exit 1; }
(cd "$fw/tail" && sha256sum -c --quiet ../tail.sha256)
for sensor in gc2375 imx481 imx586; do
  test -s "$fw/tail/qcom/sm8250/OnePlus/$sensor.bin" ||
    { echo "missing $sensor.bin, run boot/camera-tables first" >&2; exit 1; }
done

umask 022
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -a "$here/tail" "$work/device"
cp -a "$fw/tail" "$work/device/firmware"
"$top/image/boot-tail" "$release" "$work/device" "$work/tail.erofs"

# The OnePlus 8 has no init_boot partition. The built-in MSM driver needs
# the GPU firmware before init mounts the boot tail.
"$top/image/init-boot" "$work/initrd" --ramdisk "$@"
mkdir "$work/root"
(cd "$work/root" && lz4 -dc ../initrd | cpio -idm --quiet --no-absolute-filenames)
mkdir -p "$work/root/lib/firmware/qcom/sm8250/OnePlus"
for file in a650_gmu.bin a650_sqe.fw sm8250/OnePlus/a650_zap.mbn; do
  install -m644 "$fw/tail/qcom/$file" "$work/root/lib/firmware/qcom/$file"
done
(cd "$work/root" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 --reproducible --quiet) |
  lz4 -q -l -12 --favor-decSpeed - "$work/ramdisk.lz4"

# The raw v2 adapter keeps the template's AVB record. Its unsigned boot
# descriptor needs the hash of this kernel, ramdisk and module tail.
"$kernel/devices/boot/android-v2" "$template" "$release/artifacts/Image" \
  "$work/ramdisk.lz4" "$work/boot.img" --tail "$work/tail.erofs"
# Like android-gki, carry the template's build properties and salt forward.
# Including all its descriptors would also copy the old boot hash.
python3 - "$template" "$work/boot.img" <<'PY'
import os, re, subprocess, sys

template, image = sys.argv[1:]
info = subprocess.check_output(['avbtool', 'info_image', '--image', template], text=True)
header, descriptors = info.split('Descriptors:', 1)
avb = dict(re.findall(r'^([\w ]+): +(.+)$', header, re.M))
boot = dict(re.findall(r'^ +(\w[\w ]*): +(.*)$', descriptors, re.M))
props = re.findall(r"^ +Prop: (com\.android\.build\.boot\.\S+) -> '(.*)'$", descriptors, re.M)
if avb['Algorithm'] != 'NONE' or boot['Partition Name'] != 'boot':
    sys.exit('expected an unsigned boot template')
os.execvp('avbtool', ['avbtool', 'add_hash_footer', '--image', image,
    '--partition_name', 'boot', '--partition_size', str(os.path.getsize(template)),
    '--algorithm', avb['Algorithm'], '--hash_algorithm', boot['Hash Algorithm'],
    '--salt', boot['Salt'], '--flags', avb['Flags'],
    '--rollback_index', avb['Rollback Index'], '--rollback_index_location', avb['Rollback Index Location'],
    *[arg for key, value in props for arg in ('--prop', f'{key}:{value}')]])
PY
avbtool verify_image --image "$work/boot.img"
mkdir -p "$(dirname "$out")"
cp --no-clobber "$work/boot.img" "$out"
