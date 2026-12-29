#!/bin/bash
set -euo pipefail

TMP=$(mktemp -d)
cleanup() {
    umount "$TMP/mnt" 2>/dev/null || true
    rm -rf "$TMP"
}
trap cleanup EXIT
mkdir -p "$TMP/mnt"

# 1. Read factory Wi-Fi MAC from persist and configure NetworkManager before it starts.
if [ -b /dev/disk/by-partlabel/persist ] && mount -o ro,noload,nodev,nosuid,noexec /dev/disk/by-partlabel/persist "$TMP/mnt" 2>/dev/null; then
    for cand in "$TMP/mnt/wlan_mac.bin" "$TMP/mnt/wlan_mac/wlan_mac.bin"; do
        if [ -f "$cand" ]; then
            RAW_MAC=$(sed -nE 's/.*wlan0[[:space:]]*[:=][[:space:]]*([0-9a-fA-F]{12}).*/\1/p' "$cand" | head -n1 || true)
            if [ -z "$RAW_MAC" ]; then
                RAW_MAC=$(grep -oE '[0-9a-fA-F]{12}' "$cand" | head -n1 || true)
            fi
            if [ -n "$RAW_MAC" ]; then
                WIFI_MAC=$(echo "$RAW_MAC" | sed -E 's/(..)(..)(..)(..)(..)(..)/\1:\2:\3:\4:\5:\6/' | tr '[:upper:]' '[:lower:]')
                mkdir -p /run/NetworkManager/conf.d
                cat >/run/NetworkManager/conf.d/00-alioth-wifi-mac.conf <<EOF
[connection-alioth-wifi-mac]
match-device=interface-name:wlp*;interface-name:wlan*
wifi.cloned-mac-address=$WIFI_MAC
EOF
                # Derive stable locally-administered BT MAC from factory Wi-Fi MAC.
                b0=$(( (0x${RAW_MAC:0:2} | 0x02) & 0xfe ))
                b5=$(( (0x${RAW_MAC:10:2} + 1) & 0xff ))
                printf '%02x:%s:%s:%s:%s:%02x\n' \
                    "$b0" "${RAW_MAC:2:2}" "${RAW_MAC:4:2}" "${RAW_MAC:6:2}" "${RAW_MAC:8:2}" "$b5" \
                    | tr '[:upper:]' '[:lower:]' > /run/alioth-bt-mac
                break
            fi
        fi
    done
    umount "$TMP/mnt" || true
fi

# 2. Stage QCA Bluetooth firmware & NVM calibration from stock bluetooth partition.
for label in bluetooth_a bluetooth_b; do
    part="/dev/disk/by-partlabel/$label"
    [ -b "$part" ] || continue
    if mount -o ro,nodev,nosuid,noexec "$part" "$TMP/mnt" 2>/dev/null; then
        if [ -f "$TMP/mnt/image/htnv20.bin" ] && [ -f "$TMP/mnt/image/htbtfw20.tlv" ]; then
            mkdir -p /usr/lib/firmware/qca
            for f in htbtfw20.tlv htnv20.bin; do
                src="$TMP/mnt/image/$f"
                dst="/usr/lib/firmware/qca/$f"
                if [ ! -f "$dst" ] || [ "$(stat -c %s "$src")" != "$(stat -c %s "$dst")" ]; then
                    cp -f "$src" "$dst"
                    chmod 644 "$dst"
                fi
            done
            umount "$TMP/mnt" || true
            break
        fi
        umount "$TMP/mnt" || true
    fi
done
