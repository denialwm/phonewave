#!/usr/bin/env bash
# Prepare private inputs once. All filesystem reads are from local backups.
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd)
stock=$(realpath "${1:?usage: prepare-vault.sh STOCK --installed}")
[[ $# == 2 && $2 == --installed && -s "$stock/rtc-offset" && -d "$stock/sensors" ]] || {
  echo 'Expected --installed and stock rtc-offset and sensors' >&2
  exit 1
}
vault=${PHONEWAVE_VAULT:?set PHONEWAVE_VAULT}/lemonadep
mkdir -p "$(dirname "$vault")"
[[ ! -e "$vault" ]] || { echo "Vault already exists: $vault" >&2; exit 1; }
work=$(mktemp -d "$(dirname "$vault")/.lemonadep-XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
work=$(realpath "$work")
out=$work/vault
fw=$out/firmware
wifi=$fw/ath11k/WCN6855/hw1.1
mkdir -p "$out/stock" "$fw/qcom/sm8350" "$fw/qca" "$wifi"
(
  cd "$stock"
  sha256sum -c <<'SUMS'
3020b367375ab3bf7933406d4ce531ba5d32bc423cfef37d3c6dae46c9dc1563  boot_b.img
78d3bb31da579ec0df757a410457953682e80006210d36d15e4cbf49b5c70d38  bluetooth_b.img
04c63bd4fa36195b9610d29be43ae0ed0e4e0bcdfd884223b554a6d883d99db3  modem_b.img
SUMS
  cd vendor && sha256sum -c SHA256SUMS
  # F.23 specifies the signed four-pipe image, alongside other VPU variants.
  echo '724417fc77c5e4d7a8b040cf45979fe123ed5277283487ce951aa3633889d085  vpu20_4v.mbn' | sha256sum -c
)
# Reject a changed MPSS image or layout before using its sector index.
"$here/../tools/modem-index.py" "$stock/modem_b.img" | cmp - "$here/mpss.index"
cp --reflink=auto "$stock/boot_b.img" "$out/stock/boot.img"
cp "$stock"/vendor/{a660_gmu.bin,a660_sqe.fw} "$fw/qcom/"
cp "$stock"/vendor/{a660_zap.{mdt,b00,b01,b02},ipa_fws.{mdt,b00,b01,b02,b03,b04}} "$fw/qcom/sm8350/"
install -D -m 644 "$stock/vendor/vpu20_4v.mbn" "$fw/qcom/sm8350/oneplus/lemonadep/vpu20_4v.mbn"
cp "$stock/vendor/bdwlan.elf" "$wifi/board.bin"
cp "$stock/vendor/regdb.bin" "$wifi/"
# btqca requests WCN6855 files with a wcn prefix. The stock FAT image
# still uses the legacy names for this controller.
for file in hpbtfw10.tlv hpnv10.bin; do
  mcopy -i "$stock/bluetooth_b.img" "::/image/$file" "$fw/qca/wcn$file"
done
mcopy -i "$stock/modem_b.img" ::/image/{amss.bin,m3.bin} "$wifi/"
for dsp in adsp cdsp slpi; do
  mcopy -i "$stock/modem_b.img" "::/image/$dsp.mdt" "::/image/$dsp.b??" "$fw/qcom/sm8350/"
done
# Keep the signed modem and its F.23 carrier profiles together.
mcopy -s -i "$stock/modem_b.img" ::/image/modem.mdt '::/image/modem.b??' \
  ::/image/modem_pr "$fw/qcom/sm8350/"
(cd "$fw" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum) > "$out/SHA256SUMS.firmware"
install -m 600 "$stock/rtc-offset" "$out/rtc-offset"
"$here/../tools/stage-sensors.py" "$stock/sensors" "$out/hexagonrpcd"
install -m 600 "$stock/sensors/SHA256SUMS.sensors" "$out/"
(cd "$out" && sha256sum stock/boot.img SHA256SUMS.firmware rtc-offset SHA256SUMS.sensors > SHA256SUMS)
mv -T "$out" "$vault"
