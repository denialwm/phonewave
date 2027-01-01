#!/bin/sh
# Stage SDX55 firmware and per-handset EFS NV from the phone's own partitions
# (modem_a/modem_b and mdm1m9kefs1..3) into /usr/lib/firmware on first boot.
set -eu

FW=/usr/lib/firmware/qcom/sdx55m
RPROC_FW=/usr/lib/firmware/qcom/sm8250/xiaomi/alioth
part() { readlink -f "/dev/disk/by-partlabel/$1"; }

slot=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^androidboot.slot_suffix=//p')
modem_part="modem${slot:-_a}"
[ -e "/dev/disk/by-partlabel/$modem_part" ] || modem_part=modem_a

if [ ! -s "$FW/qdsp6sw.mbn" ] || [ ! -d "$RPROC_FW/modem_pr" ]; then
	mkdir -p "$FW" "$RPROC_FW"
	tmp=$(mktemp -d /run/alioth-modem-mnt.XXXXXX)
	trap 'umount "$tmp" 2>/dev/null || true; rmdir "$tmp" 2>/dev/null || true' EXIT
	blockdev --setro "$(part "$modem_part")" 2>/dev/null || true
	mount -t vfat -o ro,nodev,nosuid,noexec "$(part "$modem_part")" "$tmp"
	if [ -d "$tmp/image/sdx55m" ]; then
		cp -f "$tmp/image/sdx55m/"* "$FW"/
	fi
	if [ -d "$tmp/image/modem_pr" ]; then
		cp -rf "$tmp/image/modem_pr" "$RPROC_FW"/
	fi
	umount "$tmp"
	rmdir "$tmp"
	trap - EXIT
	echo "alioth-modem-firmware: staged SDX55 images from $modem_part"
fi

# Zeroed 512-byte fallback for SSD_KEYS slot 26
[ -s "$FW/zeros_1sector.bin" ] || dd if=/dev/zero of="$FW/zeros_1sector.bin" bs=512 count=1 status=none

# Real per-handset NV from mdm1m9kefs1..3 (read-only copy; never touches flash)
for n in 1 2 3; do
	[ -s "$FW/efs${n}_real.bin" ] && continue
	[ -e "/dev/disk/by-partlabel/mdm1m9kefs$n" ] || continue
	dd if="$(part "mdm1m9kefs$n")" of="$FW/efs${n}_real.bin" bs=1M status=none
	echo "alioth-modem-firmware: copied efs${n}_real.bin from mdm1m9kefs$n"
done
