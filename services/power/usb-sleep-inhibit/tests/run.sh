#!/bin/sh
# CLI smoke tests for usb-sleep-inhibit --root DIR --check against fake sysfs.
set -eu

root=$(cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

failures=0
check() {
	if [ "$2" = "$3" ]; then
		echo "ok   $1"
	else
		echo "FAIL $1: expected '$3', got '$2'"
		failures=$((failures + 1))
	fi
}

status() {
	"$root/usb-sleep-inhibit" --root "$work" --check
}

check "empty sysfs" "$(status)" "inactive"

mkdir -p "$work/sys/class/udc/a600000.usb" "$work/sys/class/net/usb0"
printf 'not attached\n' >"$work/sys/class/udc/a600000.usb/state"
printf '0\n' >"$work/sys/class/net/usb0/carrier"
check "dumb wall charger" "$(status)" "inactive"

printf 'suspended\n' >"$work/sys/class/udc/a600000.usb/state"
check "suspended without host" "$(status)" "inactive"

printf 'configured\n' >"$work/sys/class/udc/a600000.usb/state"
printf '1\n' >"$work/sys/class/net/usb0/carrier"
check "PC over ECM" "$(status)" "active"

rm -f "$work/sys/class/net/usb0/carrier"
check "PC over ADB/ACM without usb0" "$(status)" "active"

printf 'attached\n' >"$work/sys/class/udc/a600000.usb/state"
printf '1\n' >"$work/sys/class/net/usb0/carrier"
check "usb0 carrier fallback" "$(status)" "active"

printf 'not attached\n' >"$work/sys/class/udc/a600000.usb/state"
printf '0\n' >"$work/sys/class/net/usb0/carrier"
check "unplugged" "$(status)" "inactive"

[ "$failures" -eq 0 ]
