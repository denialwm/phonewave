#!/usr/bin/env bash
# Read the subset of the backups used by prepare-vault.sh from an already
# authorized, rooted ColorOS system. Keep separate full recovery backups.
set -euo pipefail
umask 077
serial=${1:?usage: read-boot-inputs.sh SERIAL NEW_DIRECTORY}
out=${2:?missing destination}
phone=(adb -s "$serial")
[[ $("${phone[@]}" shell getprop ro.product.model | tr -d '\r') == LE2120 ]] ||
  { echo 'Unexpected device model' >&2; exit 1; }
[[ $("${phone[@]}" exec-out su -c 'id -u' | tr -d '\r') == 0 ]] ||
  { echo 'Cannot read stock files as root' >&2; exit 1; }
mkdir -m 700 -- "$out"
mkdir "$out/vendor"
read_file() {
    local src=$1 dir=$2 name=$3 hash
    hash=$("${phone[@]}" exec-out su -c "sha256sum $src" | cut -d' ' -f1)
    [[ "$hash" =~ ^[[:xdigit:]]{64}$ ]] || { echo "Cannot hash $src" >&2; exit 1; }
    "${phone[@]}" exec-out su -c "cat $src" > "$dir/$name.part"
    echo "$hash  $dir/$name.part" | sha256sum -c --quiet
    mv -- "$dir/$name.part" "$dir/$name"
    echo "$hash  $name" >> "$dir/SHA256SUMS"
}
for part in boot_b modem_b bluetooth_b; do
    read_file "/dev/block/by-name/$part" "$out" "$part.img"
done
for file in vpu20_4v.mbn a660_gmu.bin a660_sqe.fw a660_zap.{mdt,b00,b01,b02} ipa_fws.{mdt,b00,b01,b02,b03,b04}; do
    read_file "/vendor/firmware/$file" "$out/vendor" "$file"
done
for file in bdwlan.elf regdb.bin; do
    read_file "/mnt/vendor/persist/$file" "$out/vendor" "$file"
done
(cd "$out" && sha256sum -c SHA256SUMS && cd vendor && sha256sum -c SHA256SUMS)
