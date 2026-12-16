#!/bin/sh
# Runs slot-success against a fake GPT, devinfo, bootconfig, systemd and
# qbootctl.
set -eu

root=$(cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/by-partlabel"
touch "$work/sde14" "$work/sde57"
ln -s "$work/sde14" "$work/by-partlabel/boot_a"
ln -s "$work/sde57" "$work/by-partlabel/boot_b"

# sfdisk lists boot_a with the bits in $work/bits-a and boot_b with those in
# $work/bits; lsblk names their disk.
cat >"$work/bin/sfdisk" <<FAKE
#!/bin/sh
echo 'label: gpt'
echo "/dev/sde14 : start=123558, size=24576, type=77036CD4, name=\"boot_a\", attrs=\"GUID:\$(cat "$work/bits-a")\""
echo "/dev/sde57 : start=362062, size=24576, type=20117F86, name=\"boot_b\", attrs=\"GUID:\$(cat "$work/bits")\""
FAKE
cat >"$work/bin/lsblk" <<'FAKE'
#!/bin/sh
echo sde
FAKE
# systemctl answers from $FAKE_STATE and the units listed in $FAKE_ACTIVE.
cat >"$work/bin/systemctl" <<'FAKE'
#!/bin/sh
case $1 in
is-system-running) echo "$FAKE_STATE"; [ "$FAKE_STATE" = running ] ;;
is-active) case " $FAKE_ACTIVE " in *" $3 "*) exit 0 ;; *) exit 3 ;; esac ;;
esac
FAKE
cat >"$work/bin/sleep" <<FAKE
#!/bin/sh
echo "\$1" >>"$work/slept"
FAKE
# qbootctl records its arguments and, unless $FAKE_QBOOTCTL_NOOP, sets bit 54
# on the slot it marks: -m 0 is a, -m 1 is b.
cat >"$work/qbootctl" <<FAKE
#!/bin/sh
echo "\$*" >"$work/qbootctl-args"
[ -z "\${FAKE_QBOOTCTL_NOOP-}" ] || exit 0
if [ "\$2" = 0 ]; then bits="$work/bits-a"; else bits="$work/bits"; fi
sed -i 's/\$/,54/' "\$bits"
FAKE
chmod +x "$work/bin/sfdisk" "$work/bin/lsblk" "$work/bin/systemctl" "$work/bin/sleep" "$work/qbootctl"

export PATH="$work/bin:$PATH"
# The root slot-success reads, pointing at the files above.
mkdir -p "$work/root/etc" "$work/root/usr/lib/slot-success" "$work/root/proc" "$work/root/dev/disk"
ln -s "$work/slot-success.conf" "$work/root/etc/slot-success.conf"
ln -s "$work/qbootctl" "$work/root/usr/lib/slot-success/qbootctl"
for file in bootconfig cmdline uptime; do ln -s "$work/$file" "$work/root/proc/$file"; done
ln -s "$work/by-partlabel" "$work/root/dev/disk/by-partlabel"
export FAKE_STATE=running FAKE_ACTIVE="denial.service sshd.service"

printf 'units=denial.service sshd.service\nsettle=60\n' >"$work/slot-success.conf"
echo 'androidboot.slot_suffix = "_b"' >"$work/bootconfig"
echo 'console=tty0' >"$work/cmdline"
echo '75.20 300.00' >"$work/uptime"
echo 49,51,52,53,54 >"$work/bits-a"

failures=0
check() {
    if [ "$2" = "$3" ]; then
        echo "ok   $1"
    else
        echo "FAIL $1: expected '$3', got '$2'"
        failures=$((failures + 1))
    fi
}
# run CMD: sets $out to its output and $status to its exit code.
run() {
    rm -f "$work/qbootctl-args" "$work/slept"
    if out=$("$root/slot-success" --root "$work/root" "$1" 2>&1); then status=0; else status=$?; fi
}
called() {
    if [ -f "$work/qbootctl-args" ]; then cat "$work/qbootctl-args"; else echo none; fi
}

echo 48,49,50,51 >"$work/bits"
run status
check "status counts the tries left" "$status $out" "1 Slot b: not marked successful, 1 boot try left."
echo 48,49,50,51,52,53 >"$work/bits"
run status
check "status reads seven tries" "$out" "Slot b: not marked successful, 7 boot tries left."
echo 48,49,50,54 >"$work/bits"
run status
check "status of a marked slot exits 0" "$status $out" "0 Slot b: marked successful."
echo 48,49,51,55 >"$work/bits"
run status
check "status of an unbootable slot exits 1" "$status $out" "1 Slot b: unbootable."

echo 48,49,50,51 >"$work/bits"
run mark
check "mark marks a settled boot" "$status $(called)" "0 -m 1"
check "mark reads the mark back" "$(cat "$work/bits")" "48,49,50,51,54"

run mark
check "mark leaves a marked slot alone" "$status $(called)" "0 none"

echo 48,49,50,51 >"$work/bits"
echo 'androidboot.slot_suffix = "_a"' >"$work/bootconfig"
echo 48,49,50,51 >"$work/bits-a"
run status
check "status reads the running slot" "$status $out" "1 Slot a: not marked successful, 1 boot try left."
run mark
check "mark marks slot a when Linux runs from it" "$status $(called)" "0 -m 0"
check "mark leaves the other slot alone" "$(cat "$work/bits") $(cat "$work/bits-a")" "48,49,50,51 48,49,50,51,54"
printf 'slot=b\nunits=denial.service sshd.service\n' >"$work/slot-success.conf"
echo 48,49,50,51 >"$work/bits-a"
run mark
check "mark ignores a slot line in the configuration" "$status $(called)" "0 -m 0"
printf 'units=denial.service sshd.service\nsettle=60\n' >"$work/slot-success.conf"
echo 49,51,52,53,54 >"$work/bits-a"
: >"$work/bootconfig"
echo 'console=tty0 androidboot.slot_suffix=_b' >"$work/cmdline"
run mark
check "mark reads the slot from the command line" "$status $(called)" "0 -m 1"
echo 'console=tty0' >"$work/cmdline"
echo 48,49,50,51 >"$work/bits"
run mark
check "mark takes the active slot when nothing names one" "$status $(called)" "0 -m 1"
run running
check "running names the active slot" "$out" b
echo 48,49,50,51 >"$work/bits-a"
echo 48,49,51 >"$work/bits"
run mark
check "mark takes slot a when it is the active one" "$status $(called)" "0 -m 0"
echo 48,49,50,51 >"$work/bits"
run running
check "running gives up when both slots read active" "$status" 2
run mark
check "mark marks nothing when it cannot tell the slot" "$status $(called)" "2 none"
echo 49,51,52,53,54 >"$work/bits-a"
echo 'androidboot.slot_suffix = "_b"' >"$work/bootconfig"

echo 48,49,50,51 >"$work/bits"
echo '20.50 40.00' >"$work/uptime"
run mark
check "mark waits out the settle time" "$(head -n 1 "$work/slept")" 40
echo '75.20 300.00' >"$work/uptime"

echo 48,49,50,51 >"$work/bits"
FAKE_STATE=degraded run mark
check "mark skips a degraded system" "$status $(called)" "1 none"
FAKE_ACTIVE=sshd.service run mark
check "mark skips when a unit is down" "$status $(called)" "1 none"
FAKE_STATE=starting run mark
check "mark gives up on a system that never finishes starting" "$status $(called) $(wc -l <"$work/slept")" "1 none 60"
FAKE_QBOOTCTL_NOOP=1 run mark
check "mark fails when the mark does not read back" "$status" 1

printf 'settle=soon\n' >"$work/slot-success.conf"
run status
check "a bad settle time in the configuration exits 2" "$status" 2
run bogus
check "unknown command exits 2" "$status" 2

# A Tensor phone: the slot attributes are in devinfo, no GPT bits are read
# and qbootctl never runs. devinfo_file A_TRIES A_FLAGS B_TRIES B_FLAGS
# [MAGIC] writes the magic, version 3.15, the slot records at byte 48 and a
# byte after them that marking must keep.
printf 'units=denial.service sshd.service\nsettle=60\n' >"$work/slot-success.conf"
echo 'androidboot.slot_suffix = "_b"' >"$work/bootconfig"
byte() {
    # shellcheck disable=SC2059 # the format is the octal escape
    printf "\\$(printf %03o "$1")"
}
devinfo_file() {
    {
        printf '%s\003\000\017\000' "${5-DEVI}"
        head -c 40 /dev/zero
        byte "$1"; byte "$2"; printf '\000\000'
        byte "$3"; byte "$4"; printf '\000\000'
        printf 'keep'
        head -c 8000 /dev/zero
    } >"$work/devinfo"
}
devinfo_flags() {
    od -An -tu1 -j 48 -N 12 "$work/devinfo" | tr -s ' ' | sed 's/^ //'
}
ln -s "$work/devinfo" "$work/by-partlabel/devinfo"
echo 48,49,50,54 >"$work/bits"
devinfo_file 2 3 2 4
run status
check "devinfo: status reads devinfo, not the GPT" "$status $out" "1 Slot b: not marked successful, 2 boot tries left."
run mark
check "devinfo: mark sets slot b's successful flag only" "$status $(called) $(devinfo_flags)" "0 none 2 3 0 0 2 6 0 0 107 101 101 112"
check "devinfo: mark keeps the size" "$(wc -c <"$work/devinfo")" 8060
run status
check "devinfo: status of a marked slot exits 0" "$status $out" "0 Slot b: marked successful."
run mark
check "devinfo: mark leaves a marked slot alone" "$status $out" "0 Slot b: already marked successful."
devinfo_file 0 1 3 4
echo 'androidboot.slot_suffix = "_a"' >"$work/bootconfig"
run status
check "devinfo: status of an unbootable slot exits 1" "$status $out" "1 Slot a: unbootable."
echo 'androidboot.slot_suffix = "_b"' >"$work/bootconfig"
devinfo_file 2 3 3 4
FAKE_STATE=degraded run mark
check "devinfo: mark skips a degraded system" "$status $(devinfo_flags)" "1 2 3 0 0 3 4 0 0 107 101 101 112"
devinfo_file 2 3 3 4 'ANDR'
echo 48,49,50,51 >"$work/bits"
run mark
check "devinfo: another magic is Qualcomm's devinfo, left alone" "$status $(called) $(devinfo_flags)" "0 -m 1 2 3 0 0 3 4 0 0 107 101 101 112"
rm "$work/by-partlabel/devinfo"

# A non-A/B device has only a single boot partition: status and mark exit 0.
rm "$work/by-partlabel/boot_a" "$work/by-partlabel/boot_b"
ln -s "$work/sde14" "$work/by-partlabel/boot"
: >"$work/bootconfig"
echo 'console=tty0' >"$work/cmdline"
run status
check "non-A/B: status exits 0" "$status $out" "0 Non-A/B device: no boot slot."
run mark
check "non-A/B: mark exits 0 without calling qbootctl" "$status $(called)" "0 none"

[ "$failures" -eq 0 ]
