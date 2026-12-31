# Nothing Phone (1) (spacewar)

Model A063, Qualcomm SM7325 (Snapdragon 778G+). The kernel is
linux-perpetua's `spacewar` device
(`arch/arm64/boot/dts/qcom/sm7325-nothing-spacewar.dts`), by arunk140
(linux-perpetua #186). The main camera and the ultra-wide camera's autofocus
need #429, and the main camera's gain #432. What works and what does not is in
[FEATURES.md](../../FEATURES.md).

## Boot chain

`boot` and `vendor_boot` with header version 3, `dtbo`, no `init_boot`. The
early userspace rides in `boot` as its ramdisk, as on the Phone (2), and the
kernel's FDT handoff replaces the stock tree. The modules, the firmware and
`boot/tail/` follow the ramdisk, in the filesystem `image/boot-tail` packs.

## Build

The vault, `${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/spacewar`,
holds what is not public:

- `stock/boot.img`, the boot image of Nothing OS V3.2-260416-1140, the
  template of the header and the AVB footer;
- `firmware/tail/` with `firmware/SHA256SUMS`, laid out as the tail's
  `firmware/`: `qcom/a660_sqe.fw` and `qcom/a660_gmu.bin`; `a660_zap.mbn`,
  `ipa_fws.mbn`, `vpu20_1v.mbn` and `ft3680.bin` in
  `qcom/sm7325/nothing/spacewar/`; and Wi-Fi's
  `ath11k/WCN6750/hw1.0/board-2.bin`.

    boot/build-boot.sh RELEASE boot-spacewar.img

RELEASE is a release folder as [devices/README.md](../README.md) describes.
The script leaves the video codec's drivers out: linux-perpetua #186 reports
that starting an encode resets the phone.

## Install

The image goes on the boot partition of the slot the bootloader starts, with
`fastboot flash boot boot-spacewar.img`; the other slot is left alone. The
root and the rest follow `image/README.md`.

Never write `persist`, `modemst1`, `modemst2`, `fsg` or `fsc`, which hold the
phone's own calibration and radio data.

## Notes

- The ADSP, CDSP, modem and WPSS run from the phone's own `modem` partition
  (`boot/tail/stock-firmware.conf`).
- 5 GHz Wi-Fi needs a `board-2.bin` made from the phone's own firmware.
- Sound needs a UCM profile, which is not here yet. The one in use is
  arunk140's, in [np1-perpetua](https://github.com/arunk140/np1-perpetua).
  Without the stream capped at -6 dB the TFA9873 amplifiers have no speaker
  protection.
- The fingerprint reader works with arunk140's changes to the Goodix worker,
  which are not here either.
- `boot/tail/braun/`: white balance, colour and shading come from the phone's
  stock camera tuning. The ultra-wide lens hits its stops outside the
  `travel` given there.
