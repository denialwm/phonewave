#!/bin/sh
# Checks clat's pref64 parsing. Run from the service directory.
set -eu
CLAT_TEST=1
. ./clat
fail=0
check() {
	got=$(printf '%s\n' "$1" | pref64_of)
	[ "$got" = "$2" ] || { echo "FAIL: $1 -> '$got', want '$2'"; fail=1; }
}
check 2405:6e00:64::c000:aa 2405:6e00:64::/96
check 64:ff9b::c000:ab 64:ff9b::/96
check 2001:db8:1:2:3:4:c000:aa 2001:db8:1:2:3:4::/96
check 2001:db8::1 ""
[ "$fail" = 0 ] && echo ok
exit "$fail"
