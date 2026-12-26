#!/usr/bin/env bash
# Build the Arch Linux ARM + Denial + phonewave userdata image natively on an
# aarch64 Linux host (e.g. Fedora/Ubuntu orb) without QEMU, using the upstream
# phonewave/image package lists, fstab, keyring and phonewave-system hooks.
#
# Usage (run as root on an aarch64 host):
#   build-rootfs.sh ALARM_TARBALL OUTPUT_IMG [--mirror URL] [--ssh-key PUBKEY] [--cache DIR]
set -euo pipefail

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PW=$(CDPATH= cd -- "$HERE/../../.." && pwd)
IMG="$PW/image"

usage="usage: $0 ALARM_TARBALL OUTPUT_IMG [--mirror URL] [--ssh-key PUBKEY] [--cache DIR]"
TARBALL=${1:?$usage}
OUTPUT=${2:?$usage}
shift 2

MIRROR="https://mirrors.ustc.edu.cn/archlinuxarm"
SSH_KEY=
CACHE_DIR="/var/cache/phonewave-alioth-pkg"
DENIAL_KEY="AE4108FA5E91E26BE0EE331E0F5B3AD16E023091"

while [ $# -gt 0 ]; do
  case "$1" in
    --mirror) MIRROR=${2:?missing mirror}; shift 2 ;;
    --ssh-key) SSH_KEY=${2:?missing ssh pubkey}; shift 2 ;;
    --cache) CACHE_DIR=${2:?missing cache dir}; shift 2 ;;
    *) echo "$usage" >&2; exit 2 ;;
  esac
done

[ "$(id -u)" = 0 ] || { echo "must run as root" >&2; exit 1; }
[ "$(uname -m)" = "aarch64" ] || { echo "requires an aarch64 host (native pacman)" >&2; exit 1; }
[ -f "$TARBALL" ] || { echo "missing tarball: $TARBALL" >&2; exit 1; }
[ -z "$SSH_KEY" ] || [ -f "$SSH_KEY" ] || { echo "missing ssh key: $SSH_KEY" >&2; exit 1; }

WORK=$(mktemp -d /var/tmp/phonewave-alioth-rootfs.XXXXXX)
STAGE="$WORK/stage"
TARGET="$STAGE/target"
mkdir -p "$STAGE" "$CACHE_DIR"

cleanup() {
  set +e
  if [ -n "${WORK:-}" ] && [ -d "$WORK" ]; then
    awk -v p="$WORK/" 'index($2, p) == 1 { print $2 }' /proc/mounts | sort -r | while read -r m; do
      umount "$m" 2>/dev/null || umount -l "$m" 2>/dev/null || true
    done
    if ! awk -v p="$WORK/" 'index($2, p) == 1 { found=1 } END { exit !found }' /proc/mounts; then
      rm -rf "$WORK"
    fi
  fi
}
trap cleanup EXIT

mount_min_dev() {
  local d=$1
  mkdir -p "$d"
  mount -t tmpfs -o mode=0755 tmpfs "$d"
  local node
  for node in null zero full random urandom tty; do
    touch "$d/$node"
    mount --bind "/dev/$node" "$d/$node"
  done
  ln -s /proc/self/fd "$d/fd"
  ln -s /proc/self/fd/0 "$d/stdin"
  ln -s /proc/self/fd/1 "$d/stdout"
  ln -s /proc/self/fd/2 "$d/stderr"
}

echo ">>> Extracting ALARM bootstrap into $STAGE"
bsdtar -xpf "$TARBALL" -C "$STAGE"
rm -f "$STAGE/etc/resolv.conf"
cp -L /etc/resolv.conf "$STAGE/etc/resolv.conf"

mkdir -p "$STAGE/var/cache/pacman/pkg" "$STAGE/pw-img"
mount --bind "$CACHE_DIR" "$STAGE/var/cache/pacman/pkg"
mount -t proc proc "$STAGE/proc"
mount -t sysfs sysfs "$STAGE/sys"
mount_min_dev "$STAGE/dev"
mount -t tmpfs -o mode=0755 tmpfs "$STAGE/run"

cp -a "$IMG/packages" "$IMG/fstab" "$IMG/rootfs/etc/pacman.d/phonewave-noextract.conf" \
  "$IMG/rootfs/usr/share/phonewave-system/denial-repo-key.asc" "$STAGE/pw-img/"

cat > "$STAGE/etc/pacman.d/mirrorlist" <<EOF
Server = $MIRROR/\$arch/\$repo
EOF

cat > "$STAGE/pw-img/pacman-build.conf" <<EOF
[options]
Architecture = aarch64
SigLevel = Required DatabaseOptional
LocalFileSigLevel = Optional
XferCommand = /usr/bin/curl --retry 8 --retry-all-errors --retry-delay 2 --http1.1 -fLC - -o %o %u
DisableSandbox
Include = /pw-img/phonewave-noextract.conf

[denial-phone]
SigLevel = Required TrustedOnly
Server = https://packages.denialwm.org/phone/\$arch

[core]
Server = $MIRROR/\$arch/\$repo
[extra]
Server = $MIRROR/\$arch/\$repo
[alarm]
Server = $MIRROR/\$arch/\$repo
[aur]
Server = $MIRROR/\$arch/\$repo

[denial]
SigLevel = Required TrustedOnly
Server = https://packages.denialwm.org/arch/\$arch
EOF

echo ">>> Initializing pacman keyring (ALARM + Denial)"
chroot "$STAGE" bash -euo pipefail -c "
  pacman-key --init
  pacman-key --populate archlinuxarm
  pacman-key --add /pw-img/denial-repo-key.asc
  pacman-key --lsign-key $DENIAL_KEY
"

echo ">>> Installing phonewave Denial system into clean target root"
mkdir -p "$TARGET"/{dev,proc,run,tmp,etc/pacman.d/hooks,var/lib/pacman}
mount_min_dev "$TARGET/dev"
mount -t proc proc "$TARGET/proc"
mount -t tmpfs -o mode=0755 tmpfs "$TARGET/run"
mount -t tmpfs tmpfs "$TARGET/tmp"

# Install upstream base + phonewave packages plus qcom/atheros open firmware.
chroot "$STAGE" bash -euo pipefail -c '
  mapfile -t pkgs < <(grep -hv "^\s*\(#\|$\)" /pw-img/packages/base /pw-img/packages/phonewave)
  pkgs+=(linux-firmware-qcom linux-firmware-atheros)
  pacman -r /target --config /pw-img/pacman-build.conf \
    --cachedir /var/cache/pacman/pkg \
    --hookdir /target/etc/pacman.d/hooks \
    -Sy --noconfirm "${pkgs[@]}"
'

echo ">>> Finalizing phonewave-system configuration"
UUID=$(cat /proc/sys/kernel/random/uuid)
sed "s/@ROOT_UUID@/$UUID/" "$IMG/fstab" > "$TARGET/etc/fstab"
install -d "$TARGET/usr/lib/modules"

chroot "$TARGET" /usr/lib/phonewave-system/pacman-repos > /dev/null
chroot "$TARGET" /usr/lib/phonewave-system/pacman-noextract > /dev/null
rm -f "$TARGET/etc/pacman.conf.before-denial-first" \
  "$TARGET/etc/pacman.conf.before-noextract-file"

# Clean per-device state; first boot generates machine-id, SSH host keys and keyring.
: > "$TARGET/etc/machine-id"
rm -rf "$TARGET"/etc/ssh/ssh_host_* "$TARGET/etc/pacman.d/gnupg" "$TARGET"/var/lib/pacman/sync/*
rm -f "$TARGET/etc/.updated" "$TARGET/var/.updated"
echo LANG=C.UTF-8 > "$TARGET/etc/locale.conf"
touch "$TARGET/usr/lib/clock-epoch"

if [ -n "$SSH_KEY" ]; then
  install -d -m700 "$TARGET/root/.ssh"
  install -m600 "$SSH_KEY" "$TARGET/root/.ssh/authorized_keys"
fi

# Install alioth ALSA UCM2 profile and missing braun sensor profiles (until published packages include them).
install -Dm644 "$PW/services/audio/ucm/ucm2/conf.d/sm8250/xiaomi-alioth.conf" \
  "$TARGET/usr/share/alsa/ucm2/conf.d/sm8250/xiaomi-alioth.conf"
install -Dm644 "$PW/services/audio/ucm/ucm2/Qualcomm/sm8250/xiaomi-alioth/HiFi.conf" \
  "$TARGET/usr/share/alsa/ucm2/Qualcomm/sm8250/xiaomi-alioth/HiFi.conf"
install -Dm644 "$PW/services/camera/braun/sensors/s5k3t2.toml" \
  "$TARGET/usr/share/braun/sensors/s5k3t2.toml"
install -Dm644 "$PW/services/camera/braun/sensors/s5k5e9.toml" \
  "$TARGET/usr/share/braun/sensors/s5k5e9.toml"
install -Dm644 "$IMG/rootfs/usr/lib/udev/rules.d/70-phone-session.rules" \
  "$TARGET/usr/lib/udev/rules.d/70-phone-session.rules"

# NetworkManager owns interfaces; avoid degraded systemd-networkd-wait-online failure on boot.
rm -f "$TARGET/etc/systemd/system/network-online.target.wants/systemd-networkd-wait-online.service" \
  "$TARGET/etc/systemd/system/multi-user.target.wants/systemd-networkd-wait-online.service"
ln -sf /dev/null "$TARGET/etc/systemd/system/systemd-networkd-wait-online.service"

# Start Denial in first-boot setup session (creates user account on device).
chroot "$TARGET" /usr/lib/phonewave-system/setup-session

# Record installed package manifest and assert critical packages are present.
OUT_DIR=$(dirname "$OUTPUT")
mkdir -p "$OUT_DIR"
PKGLIST="$OUT_DIR/$(basename "$OUTPUT" .img).pkglist.txt"
chroot "$TARGET" pacman -Q | sort > "$PKGLIST"
for req in denial denial-flutter-engine aleph2 phonewave-system mesa-denial vulkan-freedreno-denial linux-firmware-qcom linux-firmware-atheros; do
  grep -qxE "${req} .+" "$PKGLIST" || { echo "missing required package: $req" >&2; exit 1; }
done
[ -e "$TARGET/usr/lib/phonewave-system/root" ] || { echo "missing phonewave-system root marker" >&2; exit 1; }

umount -R "$TARGET/dev" "$TARGET/proc" "$TARGET/run" "$TARGET/tmp"
mkdir -p "$TARGET/sys"
chmod 0755 "$TARGET/dev" "$TARGET/run"
chmod 0555 "$TARGET/proc" "$TARGET/sys"
chmod 1777 "$TARGET/tmp"

SIZE_MB=$(du -s -B1M "$TARGET" | cut -f1)
IMG_MB=$((SIZE_MB + SIZE_MB / 4 + 256))
RAW="$WORK/userdata.raw"
echo ">>> Packing ext4 (${IMG_MB} MiB, UUID=$UUID) -> sparse $OUTPUT"
mkfs.ext4 -q -F -i 8192 -U "$UUID" -d "$TARGET" "$RAW" "${IMG_MB}M"
img2simg "$RAW" "$OUTPUT"
printf '%s\n' "$UUID" > "$OUT_DIR/$(basename "$OUTPUT" .img).uuid"
sha256sum "$OUTPUT" > "$OUT_DIR/$(basename "$OUTPUT" .img).sha256"
ls -lh "$OUTPUT" "$PKGLIST"
