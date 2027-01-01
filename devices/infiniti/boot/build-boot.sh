#!/bin/zsh
# Build the OnePlus 15's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware that overrides linux-firmware's and tail/. The boot userspace is
# the init_boot image of image/init-boot; no device access.
# Usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-infiniti, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu -o pipefail
N=${1:?number}
shift
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/infiniti
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=${0:A:h}
# The stock boot image of CPH2747_16.0.3.503(EX01), the release the kernel
# was tested on, is the template of the header and AVB footer.
TEMPLATE=$V/stock/boot.img
OUT=$P/releases/devices-$N-infiniti
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
echo "7c17c46b1a70aeb10ae917f6b8eaa7d9ac42d976303ed9279939c23fd92f649e  $TEMPLATE" | sha256sum -c --quiet
[[ -e $OUT/manifest.json ]] || $P/tools/devices-build infiniti $N "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
mkdir $T/device
cp -a $HERE/tail/. $T/device/
# The GPU microcode and the board's zap shader (vendor's, in super, where no
# early mount reaches), the Wi-Fi firmware and board data (the modem
# partition's image/peach/, at the names ath12k asks for) and the Bluetooth
# patch and NVM (the bluetooth partition's brhbtfw20.tlv and brhbtnv20.bin,
# the names the device tree gives), laid out as the tail's firmware/. The
# ADSP, CDSP, modem and IPA firmware come from the phone's own modem
# partition (tail/stock-firmware.conf).
(cd $V/firmware/tail && sha256sum -c --quiet SHA256SUMS)
mkdir -p $T/device/firmware
(cd $V/firmware/tail && find qcom/gen80200_* qcom/kaanapali/OnePlus/Infiniti ath12k qca -type f -print0 | cpio -0 -pdm --quiet $T/device/firmware)
# The audio topology, built from ../audio/topology/OnePlus-15.m4 with the
# AudioReach macros, Phonewave's one copy (services/audio/topology). The
# speaker protection modules' configuration comes from the stock ACDB in the
# vault, as the stock speaker graph and its sense path have it (OPLUS's media
# scene). alsatplg reports the DAI widgets the kernel adds as undefined.
ACDB=$V/reference/stock-audio/odm/etc/acdbdata/acdb_cal.acdb
ACDBCAL=${HERE:h:h:h}/services/audio/voicegen/acdbcal.py
{
	python3 $ACDBCAL $ACDB TFADSP_RX_CFG 0xB0000002 0x40CC 0xEF000000=0
	python3 $ACDBCAL $ACDB TFADSP_POST_CFG 0xB0000002 0x44FA 0xEF000000=0
	python3 $ACDBCAL $ACDB TFADSP_TX_CFG 0xB00000D5 0x4032
} > $T/acdb-cal.m4
m4 -I ${HERE:h:h:h}/services/audio/topology $T/acdb-cal.m4 $HERE/../audio/topology/OnePlus-15.m4 > $T/OnePlus-15.conf
mkdir -p $T/device/firmware/qcom/kaanapali
alsatplg -c $T/OnePlus-15.conf -o $T/device/firmware/qcom/kaanapali/OnePlus-15-tplg.bin 2>/dev/null
# The voice call profile, made from the stock ACDB as audio/voice.toml says;
# the card reads it when it probes, beside the topology.
python3 ${HERE:h:h:h}/services/audio/voicegen/voiceprofile.py $HERE/../audio/voice.toml \
	$T/device/firmware/qcom/kaanapali/OnePlus-15-voice.bin
# The speaker protection and post-processing modules the topology registers,
# stock odm's lib/rfsa/adsp, for the ADSP's audio domain, which looks in
# the tail's dsp/adsp first (fastrpc-audio's audio-libraries.conf).
(cd $V/dsp/adsp && sha256sum -c --quiet SHA256SUMS)
mkdir -p $T/device/dsp/adsp
cp $V/dsp/adsp/{libtfadsp_sb5_5_rx,libtfadsp_sb5_5_tx,nlc_bgth_v1_5}.so $T/device/dsp/adsp/
# The fingerprint sensor's signed app, assembled from the stock odm's split
# uff_gx (the vault's firmware/factory/odm/firmware), where sensor.conf
# names it.
mkdir -p $T/device/firmware/uff
python3 - ${HERE:h:h:h}/services/fingerprint/uff/build $V/firmware/factory/odm/firmware \
	$T/device/firmware/uff/uff_gx.elf <<'PY'
import hashlib, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from assemble_firmware import assemble
data, _ = assemble(Path(sys.argv[2]), 'uff_gx')
assert hashlib.sha256(data).hexdigest() == '23fee33a8d8b1f37639da11c83162612a5dc01e5b7cb955cf7ffce99d43af9f9'
Path(sys.argv[3]).write_bytes(data)
PY
${HERE:h:h:h}/image/boot-tail $OUT $T/device $T/tail.erofs

mkdir -p $V/boot
cd $V/boot
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/android-gki boot $TEMPLATE kernel-Image-$N boot-$NAME.img --tail $T/tail.erofs
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
