#!/bin/zsh
# Build the Pad 3's own build of linux-perpetua and its boot image: the
# kernel, then the filesystem image/boot-tail packs with its modules, the
# firmware the image does not carry and tail/. The boot userspace is
# the init_boot image of image/init-boot; no device access.
# Usage: build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
#   (release <version>-devicesN-erhai, built unless it exists; writes the
#   vault's boot/boot-NAME.img, NAME defaulting to N)
set -eu -o pipefail
N=${1:?number}
shift
NAME=$N
[[ ${1:-} == --name ]] && { NAME=${2:?name}; shift 2 }
P=${PERPETUA_BUILD:-/mnt/development/denial-os/linux-perpetua-build}
V=${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/erhai
K=${PHONEWAVE_KERNEL:-/mnt/development/denial-os/linux-perpetua}
HERE=${0:A:h}
# This unit's own stock boot_b, the template of the header and AVB
# footer, checked against the vault's stock/SHA256SUMS.
TEMPLATE=$V/stock/boot_b-template.img
OUT=$P/releases/devices-$N-erhai
# Vault images are never rewritten: a name is used once.
[[ ! -e $V/boot/boot-$NAME.img ]] || { echo "boot-$NAME.img is already in the vault; take a new name" >&2; exit 1 }
(cd $V/stock && sha256sum -c --quiet SHA256SUMS)
# The Pad 3's kernel is the erhai kernel of linux-perpetua (the erhai
# commits against the perpetua release).
[[ -e $OUT/manifest.json ]] || $P/tools/devices-build erhai $N "$@"
REL=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["release"])' $OUT/manifest.json)

T=$(mktemp -d)
trap 'rm -rf $T' EXIT
mkdir $T/device
cp -a $HERE/tail/. $T/device/
# The Wi-Fi firmware and board data of the WCN7860 (ath12k), its Bluetooth
# RAM patch and NVM (hci_qca, qca/gng*), the touch panel's firmware, and
# the GPU microcode and the board's zap shader, the video codec's firmware,
# the speaker amplifiers' tuning and the ADSP's audio topology, laid
# out as the tail's firmware/, at the names the kernel asks for. The
# topology is built from audio/topology/OnePlus-Pad3-tdm.m4; the rest are
# copies of this unit's stock files (the vault's firmware/tail/
# ORIGIN-mainline.txt): the Wi-Fi set from the modem partition's
# image/peach/ under other names, the Bluetooth, GPU and video files from the
# vendor partition in super, so image/stock-firmware, which binds one folder of one partition
# as it is, cannot provide them. The ADSP and CDSP firmware comes from the
# tablet's own modem partition (tail/stock-firmware.conf).
(cd $V/firmware/tail && sha256sum -c --quiet SHA256SUMS)
mkdir $T/device/firmware
(cd $V/firmware/tail && find ath12k/WCN7860/hw2.0 novatek/erhai qcom/sm8750/erhai \
	qcom/gen80000_sqe.fw qcom/gen80000_gmu.bin qcom/gen80000_aqe.fw qca/gng* \
	-type f -print0 | cpio -0 -pdm --quiet $T/device/firmware)
# Build the audio topology from ../audio/topology/OnePlus-Pad3-tdm.m4 so the
# boot image always carries the topology this repository describes (including
# DisplayPort audio). Filter only the expected undefined-widget lines for
# kernel-provided DAI widgets so real alsatplg errors stay visible on stderr.
# The AudioReach macros are Phonewave's one copy, services/audio/topology.
m4 -I ${HERE:h:h:h}/services/audio/topology $HERE/../audio/topology/OnePlus-Pad3-tdm.m4 > $T/OnePlus-Pad3-tdm.conf
mkdir -p $T/device/firmware/qcom/sm8750
rc=0
alsatplg -c $T/OnePlus-Pad3-tdm.conf -o $T/device/firmware/qcom/sm8750/OnePlus-Pad3-tplg.bin 2>$T/alsatplg.err || rc=$?
grep -vE "undefined (sink|source) widget/stream '(Secondary TDM0 Playback|RX_CODEC_DMA_RX_0 Playback|TX_CODEC_DMA_TX_3 Capture|DISPLAY_PORT_RX_0 Playback|VA_CODEC_DMA_TX_0 Capture)'" $T/alsatplg.err >&2 || true
(( rc == 0 )) || exit $rc
${HERE:h:h:h}/image/boot-tail $OUT $T/device $T/tail.erofs

mkdir -p $V/boot
cd $V/boot
[[ -e kernel-Image-$N ]] || cp $OUT/artifacts/Image kernel-Image-$N
cmp -s kernel-Image-$N $OUT/artifacts/Image || { echo "kernel-Image-$N differs from release $N" >&2; exit 1 }
$K/devices/boot/android-gki boot $TEMPLATE kernel-Image-$N boot-$NAME.img --tail $T/tail.erofs
sha256sum boot-$NAME.img >> SHA256SUMS
echo "built boot-$NAME.img ($REL)"
