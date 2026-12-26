# Xiaomi Redmi K40 / POCO F3 (alioth)

Qualcomm SM8250 (Snapdragon 870), 6.67-inch 1080x2400 Samsung AMS667XX01 AMOLED
(90/120 Hz), FocalTech FT8756 SPI touch, PM8150B charger/fuel gauge (USB-PD up
to 9V/3A), dual CS35L41 speaker amplifiers + WCD9380 USB-C analog headset/mic,
four cameras (IMX582 48 MP, IMX355 8 MP UW, S5K5E9 5 MP macro, S5K3T2 20 MP
front), SDX55 5G/GNSS modem (`dmail`), QCA6390 Wi-Fi/BT (`ath11k_pci`).

## Boot chain

Stock ABL boots slot B (`boot_b`, 192 MiB) using an Android version 2 boot image
(`Image.gz` + `alioth.dtb` + shared `phonewave` `ramdisk.lz4` + EROFS boot tail
containing kernel modules, device firmware and `boot/tail/` device config).
Slot A is left untouched for rollback.

`boot/tail/phone.conf` enables the shared `dmail`, `hexagonrpcd@sdsp` and
`rtc-offset` units. External SDX55M staging (`alioth-modem`), thermal ICL
throttling (`alioth-charge-guard`), QCA Bluetooth firmware staging and factory
Wi-Fi/BT MAC setup (`alioth-wireless`), and the cold-boot SLPI workaround
(`alioth-hexagonrpcd-unstick`) still live in `boot/tail/` until moved or
replaced by shared services.

Stock `dtbo_b` fails overlay application against the mainline DTB; zeroing the
first 4 KiB of `dtbo_b` causes ABL to skip the overlay and pass the boot image
DTB cleanly (keep a backup of `dtbo_b` before zeroing).

## Packaging

```sh
# 1. Boot image (Image.gz + alioth.dtb + shared ramdisk.lz4 + EROFS tail)
devices/alioth/boot/build-boot.sh RELEASE_DIR OUTPUT_IMG --firmware-dir FW_DIR [--modem-bin-dir DIR] [--dev-access]

# 2. Denial rootfs image (Arch Linux ARM + [denial] + [denial-phone] + qcom/atheros firmware)
sudo devices/alioth/boot/build-rootfs.sh ArchLinuxARM-aarch64-latest.tar.gz userdata.img [--ssh-key PUBKEY]
```

`FW_DIR` provides firmware staged into `/usr/lib/modules/<release>/firmware/`:
- `qcom/a650_gmu.bin`, `qcom/a650_sqe.fw` (upstream linux-firmware >= 0x095)
- `qcom/sm8250/xiaomi/alioth/{a650_zap.mbn,a650_zap.b02,adsp.mbn,cdsp.mbn,slpi.mbn,venus.mbn,ipa_fws.mbn}`
- `cirrus/cs35l41-dsp1-spk-prot*`, `qca/htbtfw20.tlv`

## Flashing and recovery

```sh
fastboot --set-active=b
fastboot flash boot_b boot-alioth.img
fastboot flash userdata userdata.img
fastboot reboot
```

Return to slot A:

```sh
fastboot --set-active=a
```
