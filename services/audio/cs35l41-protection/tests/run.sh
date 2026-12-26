#!/bin/bash
# cs35l41-protection against a fake amixer that keeps the controls' values
# and adds the protection firmware's controls once its preload switch is on:
# the calibration formats set every control and the ready file; a bad
# calibration, or levels above the ceiling, leave every amplifier muted
# before any firmware loads; another card and a phone without the conf are
# left alone.
set -u
here=$(cd -- "$(dirname -- "$0")" && pwd)
prog=$here/../cs35l41-protection
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail=0
bad() { echo "FAIL: $*"; fail=1; }
rel=$(uname -r)

mkdir -p "$work/bin"
cat > "$work/bin/amixer" <<'EOF'
#!/bin/bash
args=("$@")
[[ ${args[0]} == -q ]] && args=("${args[@]:1}")
name=${args[3]#name=}
key=$(printf %s "$name" | tr ' /' '__')
case ${args[2]} in
cset)
	v=${args[4]}
	echo "[$name] $v" >> "$FAKE/log"
	[[ $name == *"PCM Source" && $v == DSP ]] && v=1
	printf %s "$v" > "$FAKE/$key"
	if [[ $name == *"DSP1 Preload Switch" && $v == 1 ]]; then
		touch "$FAKE/loaded-${name%DSP1 Preload Switch}x"
	fi
	;;
cget)
	if [[ $name == *"DSP1 Protection cd"* ]]; then
		[[ -e "$FAKE/loaded-${name%DSP1 Protection cd*}x" ]] || exit 1
	fi
	echo "  : values=$(cat "$FAKE/$key" 2>/dev/null)"
	;;
esac
exit 0
EOF
printf '#!/bin/sh\n' > "$work/bin/loginctl"
printf '#!/bin/sh\n' > "$work/bin/systemctl"
chmod 755 "$work/bin/"*

# A fake root for one phone: the conf, the card's id, the calibration.
phone() { # NAME CARD-ID
	root=$work/$1
	mkdir -p "$root/usr/lib/modules/$rel" "$root/proc/asound/card0" "$root/run/persist/audio" "$root/fake"
	echo "$2" > "$root/proc/asound/card0/id"
}
run() { # NAME -> exit status; the log in $work/NAME/fake/log
	root=$work/$1
	find "$root/fake" -mindepth 1 -delete
	: > "$root/fake/log"
	FAKE=$root/fake PATH=$work/bin:$PATH "$prog" --root "$root" controlC0 > "$root/out" 2>&1
}
last() { grep -F "[$2]" "$work/$1/fake/log" | tail -n 1 | sed 's/^.*] //'; }
ready() { [[ -e $work/$1/run/test-speakers/ready ]]; }

phone xiaomi Pro
cat > "$work/xiaomi/usr/lib/modules/$rel/cs35l41-protection.conf" <<'EOF'
card=Pro
ready=/run/test-speakers/ready
amplifiers=("Left " "Right ")
calibration=xiaomi
calibration_files=(/run/persist/audio/left.txt /run/persist/audio/right.txt)
analog=18
digital=817
dre=1
soft_ramp=4ms
EOF
printf 'status = 1, Impedance = 6.55, cal_r = 9163, ambient = 30, checksum = 9164\n' > "$work/xiaomi/run/persist/audio/left.txt"
printf 'status = 1, Impedance = 6.80, cal_r = 9420, ambient = 28, checksum = 9421\n' > "$work/xiaomi/run/persist/audio/right.txt"
run xiaomi || bad "xiaomi: $(cat "$work/xiaomi/out")"
ready xiaomi || bad "xiaomi: no ready file"
[[ $(last xiaomi "Left DSP1 Protection cd CAL_R") == 0x00,0x00,0x23,0xcb ]] || bad "xiaomi: left CAL_R"
[[ $(last xiaomi "Right DSP1 Protection cd CAL_CHECKSUM") == 0x00,0x00,0x24,0xcd ]] || bad "xiaomi: right CAL_CHECKSUM"
[[ $(last xiaomi "Right PCM Soft Ramp") == 4ms && $(last xiaomi "Left DRE Switch") == 1 ]] || bad "xiaomi: DRE or soft ramp"
[[ $(last xiaomi "Left Analog PCM Volume") == 18 && $(last xiaomi "Right Digital PCM Volume") == 817 ]] || bad "xiaomi: levels"
[[ $(grep -c . "$work/xiaomi/fake/log") == 30 ]] || bad "xiaomi: $(grep -c . "$work/xiaomi/fake/log") writes, not 30"

printf 'status = 1, Impedance = 6.80, cal_r = 9420, ambient = 28, checksum = 9999\n' > "$work/xiaomi/run/persist/audio/right.txt"
run xiaomi && bad "xiaomi: a bad checksum passed"
ready xiaomi && bad "xiaomi: ready after a bad checksum"
grep -q Firmware "$work/xiaomi/fake/log" && bad "xiaomi: firmware loaded before the calibration was checked"
[[ $(last xiaomi "Left Digital PCM Volume") == 0 && $(last xiaomi "Right Digital PCM Volume") == 0 ]] || bad "xiaomi: not muted after a bad checksum"

phone pixel P6
cat > "$work/pixel/usr/lib/modules/$rel/cs35l41-protection.conf" <<'EOF'
card=P6
ready=/run/test-speakers/ready
amplifiers=("" "R ")
calibration=pixel
calibration_files=(/run/persist/audio/speaker.cal)
analog_max=20
digital_max=817
EOF
cal=$work/pixel/run/persist/audio/speaker.cal
python3 -c 'import struct, sys; open(sys.argv[1], "wb").write(struct.pack("<12I", *map(int, sys.argv[2:])))' "$cal" \
	8800 1 8801 27 20 817 9100 1 9101 26 18 700
run pixel || bad "pixel: $(cat "$work/pixel/out")"
ready pixel || bad "pixel: no ready file"
[[ $(last pixel "R DSP1 Protection cd CAL_R") == 0x00,0x00,0x23,0x8c ]] || bad "pixel: bottom CAL_R"
[[ $(last pixel "Analog PCM Volume") == 20 && $(last pixel "R Digital PCM Volume") == 700 ]] || bad "pixel: levels"
grep -q "DRE Switch" "$work/pixel/fake/log" && bad "pixel: DRE set without dre="
[[ $(grep -c . "$work/pixel/fake/log") == 26 ]] || bad "pixel: $(grep -c . "$work/pixel/fake/log") writes, not 26"

python3 -c 'import struct, sys; open(sys.argv[1], "wb").write(struct.pack("<12I", *map(int, sys.argv[2:])))' "$cal" \
	8800 1 8801 27 21 817 9100 1 9101 26 18 700
run pixel && bad "pixel: a level above analog_max passed"
ready pixel && bad "pixel: ready with a level above analog_max"
[[ $(last pixel "Digital PCM Volume") == 0 && $(last pixel "R Digital PCM Volume") == 0 ]] || bad "pixel: not muted"

echo Dp > "$work/pixel/proc/asound/card0/id"
run pixel || bad "another card: exit status"
[[ -s $work/pixel/fake/log ]] && bad "another card: controls written"

phone calr XiaomiPad6Pro
cat > "$work/calr/usr/lib/modules/$rel/cs35l41-protection.conf" <<'EOF'
card=XiaomiPad6Pro
ready=/run/test-speakers/ready
amplifiers=("TL " "TR " "BL " "BR ")
calibration=calr
calibration_files=(/run/persist/audio/crus_calr.bin)
analog=18
digital=817
dre=1
soft_ramp=4ms
EOF
python3 -c 'import struct, sys; open(sys.argv[1], "wb").write(struct.pack("<4I", 9163, 9420, 9000, 9100))' \
	"$work/calr/run/persist/audio/crus_calr.bin"
run calr || bad "calr: $(cat "$work/calr/out")"
ready calr || bad "calr: no ready file"
[[ $(last calr "TL DSP1 Protection cd CAL_R") == 0x00,0x00,0x23,0xcb ]] || bad "calr: TL CAL_R"
[[ $(last calr "TR DSP1 Protection cd CAL_CHECKSUM") == 0x00,0x00,0x24,0xcd ]] || bad "calr: TR CAL_CHECKSUM"
grep -q 'CAL_AMBIENT' "$work/calr/fake/log" && bad "calr: CAL_AMBIENT written without ambient"
[[ $(last calr "BL PCM Soft Ramp") == 4ms && $(last calr "BR DRE Switch") == 1 ]] || bad "calr: DRE or soft ramp"
[[ $(last calr "TL Analog PCM Volume") == 18 && $(last calr "BR Digital PCM Volume") == 817 ]] || bad "calr: levels"
[[ $(grep -c . "$work/calr/fake/log") == 56 ]] || bad "calr: $(grep -c . "$work/calr/fake/log") writes, not 56"

printf '\x01\x02\x03' > "$work/calr/run/persist/audio/crus_calr.bin"
run calr && bad "calr: a short calibration passed"
ready calr && bad "calr: ready after a short calibration"
[[ $(last calr "TL Digital PCM Volume") == 0 && $(last calr "BR Digital PCM Volume") == 0 ]] || bad "calr: not muted"

phone none P6
run none || bad "no conf: exit status"
[[ -s $work/none/fake/log ]] && bad "no conf: controls written"

[[ $fail == 0 ]] && echo "cs35l41-protection: all checks pass"
exit "$fail"
