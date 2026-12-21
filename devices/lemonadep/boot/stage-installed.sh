#!/usr/bin/env bash
# Extra userspace support for a generic Denial Mobile root. Work entirely
# on the host. Nothing installed here changes the writable root partition.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
src=$(realpath "$here/../../../services")
mobile=$(realpath "${1:?usage: stage-installed.sh MOBILE_DIRECTORY DEVICE_TAIL}")
device=$(realpath "${2:?missing device staging directory}")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"

# Link against the same glibc and loader as the phone. Only extract the
# required files. debugfs does not fail the command for a missing path.
simg2img "$mobile/userdata.img" root.ext4
libs=(Scrt1.o crti.o crtn.o ld-linux-aarch64.so.1 libc.so libc.so.6
      libc_nonshared.a libgcc_s.so.1 libm.so libm.so.6 libmvec.so.1
      libdl.a libpthread.a libutil.a librt.a)
mkdir -p sysroot/usr/lib
for file in "${libs[@]}"; do
    echo "dump /usr/lib/$file sysroot/usr/lib/$file"
done >extract
debugfs -f extract root.ext4 >extract.log 2>&1
rm -- root.ext4
for file in "${libs[@]}"; do
    [[ -s sysroot/usr/lib/$file ]] || { cat extract.log >&2; exit 1; }
done
"$here/build-services.sh" sysroot services
install -Dm755 -t "$device/libexec" services/{braun,braunctl,steinerd,steinerctl}
# Only extra gain models. The root has IMX471 and GC02M1.
install -Dm644 -t "$device/braun/sensors" "$src"/camera/braun/sensors/{imx766,imx789,ov08a10}.toml
"$here/stage-overlay.sh" installed "$device"

# Add the phone's profile to the release's other UCM devices. A two-layer
# read-only overlay leaves the packaged USB profiles and /usr intact.
ucm=$src/audio/ucm/ucm2
install -Dm644 "$ucm/conf.d/sm8250/OnePlus 9 Pro.conf" "$device/ucm2/conf.d/sm8250/OnePlus 9 Pro.conf"
install -Dm644 -t "$device/ucm2/Qualcomm/sm8350/OnePlus-9-Pro" "$ucm"/Qualcomm/sm8350/OnePlus-9-Pro/*.conf
