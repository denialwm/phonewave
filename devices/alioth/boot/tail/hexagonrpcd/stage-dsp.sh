#!/bin/sh
# Stage SLPI sensor DSP shared libraries (sdsp/*) read-only from the phone's
# dsp partition into /run/hexagonrpcd/dsp. Tries booted slot first, then dsp_a/dsp_b.
set -eu

slot=$(tr ' ' '\n' < /proc/cmdline | sed -n 's/^androidboot.slot_suffix=//p')
other=_a
[ "$slot" = "_a" ] && other=_b

for cand in "dsp${slot}" "dsp${other}" dsp_a dsp_b dsp; do
	part="/dev/disk/by-partlabel/$cand"
	[ -e "$part" ] || continue
	tmp=$(mktemp -d /run/hexagonrpcd-dsp.XXXXXX)
	blockdev --setro "$(readlink -f "$part")" 2>/dev/null || true
	if mount -t ext4 -o ro,noload,nodev,nosuid,noexec "$part" "$tmp" 2>/dev/null; then
		if [ -d "$tmp/sdsp" ] && [ -n "$(ls -A "$tmp/sdsp" 2>/dev/null)" ]; then
			mkdir -p /run/hexagonrpcd/dsp
			cp -a "$tmp/sdsp/." /run/hexagonrpcd/dsp/
			umount "$tmp"
			rmdir "$tmp"
			echo "stage-dsp: staged sdsp libraries from $cand"
			exit 0
		fi
		umount "$tmp"
	fi
	rmdir "$tmp"
done

echo "stage-dsp: warning: no sdsp directory found on dsp partitions" >&2
exit 0
