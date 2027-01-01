#!/bin/bash
set -euo pipefail

[ -s /run/alioth-bt-mac ] || exit 0
MAC=$(tr -d '[:space:]' </run/alioth-bt-mac | tr '[:upper:]' '[:lower:]')
[ -n "$MAC" ] || exit 0

cur_addr() {
    btmgmt --index 0 info 2>/dev/null \
        | sed -nE 's/^[[:space:]]*addr ([0-9a-fA-F:]{17}).*/\1/p' \
        | head -n1 \
        | tr '[:upper:]' '[:lower:]' || true
}

for _ in $(seq 1 30); do
    if btmgmt --index 0 info >/dev/null 2>&1; then
        break
    fi
    sleep 0.5
done

for _ in $(seq 1 15); do
    if [ "$(cur_addr)" = "$MAC" ]; then
        break
    fi
    btmgmt --index 0 power off >/dev/null 2>&1 || true
    if btmgmt --index 0 public-addr "$MAC" >/dev/null 2>&1; then
        break
    fi
    sleep 0.5
done

# Setting public-addr resets hci0 while QCA NVM reloads; wait for it to return.
for _ in $(seq 1 20); do
    if btmgmt --index 0 info >/dev/null 2>&1; then
        btmgmt --index 0 power on >/dev/null 2>&1 || true
        exit 0
    fi
    sleep 0.5
done
