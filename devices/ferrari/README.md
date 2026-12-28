# Realme GT2 Pro (`ferrari` / `RMX3301`)

Snapdragon 8 Gen 1 (`sm8450`), 1440x3216 60/90/120 Hz Samsung S6E3HC3 LTPO
AMOLED, Synaptics S3908 touch, Goodix G7 (Delmar) optical under-display
fingerprint sensor, dual TFA9874 speakers + WCD9385 codec, WCN6856 Wi-Fi/BT,
and quad cameras (IMX766 main, S5KJN1 ultrawide, IMX615 front, GC02M1
microscope).

## Vault inputs

`ferrari` has no `init_boot` partition (Android 12 launch, boot header v4), so
`boot/build-boot.sh` packs the kernel, Phonewave universal ramdisk (`--ramdisk`),
and the EROFS boot tail (`--tail`) into `boot.img` using the phone's own stock
`boot_a.img` as template.

Non-redistributable stock files expected under `$PHONEWAVE_VAULT/ferrari/`:

- `stock/boot.img`: stock `boot_a` partition backup (header/AVB template).
- `firmware/tail/`:
  - `qcom/gmu_gen70000.bin`
  - `qcom/a730_sqe.fw` (from upstream `linux-firmware`)
  - `qcom/sm8450/ferrari/a730_zap.{b00,b01,b02,elf,mdt,mbn}` (OPLUS signed zap)
  - `qcom/sm8450/ferrari/vpu20_4v.mbn` (Iris video codec firmware)
  - `qcom/sm8450/Realme-GT2-Pro-voice.bin` (generated with `services/audio/voicegen` and `audio/voice.toml`)
  - `goodix/goodixfp.elf` (assembled from stock `goodixfp.b00..b07`)
  - `ath11k/WCN6855/hw2.0/{board-2.bin,regdb.bin}` (merged ODM `bdwlang.elf` + `regdb.bin`)
  - `qca/{hpbtfw21.tlv,hpnv21.bin,hpnv21g.bin}` (plus `wcnhpbtfw21.tlv` / `wcnhpnv21g.bin` symlinks)
- `firmware/stock-firmware.conf` and `firmware/stock-firmware.sha256` (ADSP/CDSP/SLPI/MPSS/IPA/WCN6856 firmware mounted read-only from the phone's own `modem` partition).

## Building the boot image

```sh
PERPETUA_BUILD=/path/to/perpetua-build \
PHONEWAVE_KERNEL=/path/to/linux-perpetua \
PHONEWAVE_VAULT=/path/to/device-vault \
  devices/ferrari/boot/build-boot.sh \
    /path/to/perpetua-build/releases/devices-1-ferrari \
    boot-ferrari.img
```

Test non-persistently first:

```sh
fastboot boot boot-ferrari.img
```
