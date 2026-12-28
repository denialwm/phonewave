#!/usr/bin/env bash
# Build the ASUS Zenbook A16's linux-perpetua release and stage its UEFI boot
# bundle (vmlinuz-ux3607oa, ux3607oa.dtb, systemd-boot entry, and SHA256SUMS)
# through linux-perpetua's devices/boot/uefi. No device access.
#
# Usage:
#   devices/ux3607oa/boot/build-boot.sh N [--name NAME] [--objdir OBJDIR] [--out OUTDIR] [--options CMDLINE]
#
# Writes $PHONEWAVE_VAULT/ux3607oa/boot/uefi-NAME/ (NAME defaulting to N)
# unless --out is given. Vault outputs are never overwritten.
set -euo pipefail

N=${1:?usage: build-boot.sh N [--name NAME] [--objdir OBJDIR] [--out OUTDIR] [--options CMDLINE]}
shift

NAME=$N
OBJDIR=
OUTDIR=
CMDLINE='driver_async_probe=xhci-hcd root=PARTUUID=<ROOT_PARTUUID> rootfstype=btrfs rootflags=compress=zstd:3 rootwait rw quiet loglevel=3 selinux=0 systemd.gpt_auto=0 console=tty0'

while [ $# -gt 0 ]; do
    case "$1" in
        --name) NAME=${2:?--name requires a value}; shift 2 ;;
        --objdir) OBJDIR=${2:?--objdir requires a value}; shift 2 ;;
        --out) OUTDIR=${2:?--out requires a value}; shift 2 ;;
        --options) CMDLINE=${2:?--options requires a value}; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/ux3607oa
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}

[ -x "$K/devices/boot/uefi" ] || {
    echo "build-boot.sh: $K/devices/boot/uefi not found or not executable" >&2
    exit 1
}

if [ -z "$OUTDIR" ]; then
    OUTDIR="$V/boot/uefi-$NAME"
    [ ! -e "$OUTDIR" ] || {
        echo "uefi-$NAME is already in the vault; take a new name" >&2
        exit 1
    }
fi

if [ -n "$OBJDIR" ]; then
    KERNEL="$OBJDIR/arch/arm64/boot/vmlinuz.efi"
    [ -f "$KERNEL" ] || KERNEL="$OBJDIR/arch/arm64/boot/Image"
    DTB="$OBJDIR/arch/arm64/boot/dts/qcom/glymur-asus-zenbook-a16-ux3607oa.dtb"
    REL=$(cat "$OBJDIR/include/config/kernel.release" 2>/dev/null || echo "local")
else
    OUT="$P/releases/devices-$N-ux3607oa"
    [ -e "$OUT/manifest.json" ] || "$P/tools/devices-build" ux3607oa "$N"
    KERNEL="$OUT/artifacts/vmlinuz.efi"
    [ -f "$KERNEL" ] || KERNEL="$OUT/artifacts/Image"
    DTB="$OUT/artifacts/ux3607oa.dtb"
    REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' "$OUT/manifest.json")
fi

"$K/devices/boot/uefi" "$KERNEL" "$DTB" "$OUTDIR" \
    --title "ASUS Zenbook A16 ($REL)" \
    --entry-name "ux3607oa-$NAME" \
    --kernel-name "vmlinuz-ux3607oa" \
    --dtb-name "ux3607oa.dtb" \
    --options "$CMDLINE"

echo "built uefi-$NAME ($REL) in $OUTDIR"
