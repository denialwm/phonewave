# ASUS Zenfone 9 (ai2202)

ASUS AI2202, Qualcomm SM8475 (Snapdragon 8+ Gen 1). The kernel is
linux-perpetua's `ai2202` device
(`arch/arm64/boot/dts/qcom/sm8475-asus-ai2202.dts`). What works and what
does not is in [FEATURES.md](../../FEATURES.md).

## Boot chain

Android 12/13 (vendor `SKQ1.220406.001`) on a 5.10 kernel: `boot` (header
version 4, kernel + ramdisk), `vendor_boot` (vendor ramdisk, device tree,
bootconfig), `dtbo`, `recovery`, `vbmeta`. There is no `init_boot` partition,
so the shared early userspace (`image/init-boot`) rides in `boot` behind
the kernel; the kernel's FDT handoff replaces the bootloader's live tree
(`Qualcomm Technologies, Inc. ASUS AI2202 8475 PR2`). The modules,
firmware and `boot/tail/` follow the ramdisk in `image/boot-tail`.

The reference unit runs with a **locked** bootloader (`unlocked = no`) and
an enrolled AVB public key chained from `vbmeta_a` (`rollback_index = 0`,
changed descriptor `[16]` = `boot` only; `vendor_boot`, `dtbo`,
`vbmeta_system` and dynamic partitions remain stock). Slot B keeps stock
Android untouched as recovery.

## Display

Samsung AMS592YP01, 1080x2400 at 120 Hz, DSI command mode with DSC 1.1
(`panel-samsung-ams592yp01`, 16-bit large-DCS brightness).

## Vault and firmware

The vault, `${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/ai2202`,
holds private binaries that are not checked into git:

- `stock/boot.img`: the stock `boot_a` image (`SKQ1.220406.001`, SHA-256
  `78a9dd70f556c3e55564c0c8ebfefcd6fcf20eac28ff127b0fc9c8656adc1bf2`).
  Since `b97de7693b03` in `linux-perpetua`, `devices/boot/android-gki`
  drops the stock v4 boot signature automatically (`signature_size = 0`),
  so the stock `boot.img` works directly as the template.
- `firmware/tail/` with `SHA256SUMS`:
  - `qcom/a730_sqe.fw` and `qcom/gmu_gen70000.bin` (GPU microcode from stock `vendor`),
  - `qca/hpbtfw21.tlv`, `qca/hpnv21.bin`, `qca/hpnv21g.bin` (WCN6856 Bluetooth NVM/patch from stock `bluetooth`),
  - `ath11k/WCN6855/hw2.1/*` (WCN6855 Wi-Fi firmware and board data).

The ADSP, CDSP, modem, `pd-mapper` JSONs and IPA firmware come from the
booted slot's `modem` partition, and the GPU zap shader (`a730_zap.mbn`),
video firmware (`vpu20_4v.mbn`) and TrustZone-accepted SLPI image
(`slpi.mdt`) come from `super`'s `vendor` partition via
`boot/tail/stock-firmware.conf`. (`modem` also carries a `slpi.mdt` build
that TrustZone rejects on `ai2202`; placing `vendor/firmware` above
`modem/image` in overlay order ensures the `vendor` SLPI is served.)

## Build

    boot/build-boot.sh RELEASE boot_a.img

## Install

Writes **only** `boot_a` (and `vbmeta_a` chained at `rollback_index = 0`
when the bootloader is locked) from fastboot (`Power + Volume Up` from
off):

    fastboot flash boot_a boot_a.img
    fastboot flash vbmeta_a vbmeta_a.img   # locked bootloader with enrolled AVB key
    fastboot reboot

Never write: anything on slot B (`*_b`), the active slot attribute, the
partition table, `vendor_boot_a`, `dtbo_a`, `abl*`, `recovery*`,
`vbmeta_system*`, `super` stock logical partitions, `persist`,
`modemst1`, `modemst2`, `fsg`, `fsc`, or any AVB image with
`rollback_index > 0`.

## Notes

- **VoLTE / IMS (`[ims]` in `dmail/device.toml`):** uses the stock Android 14
  build identity (`asus` / `ASUS_AI2202` / `UKQ1.230924.001` / `14` / `34`).
  ASUS ships 122 carrier MBNs with `IMS_enable=1` and a `ROW_v3` fallback
  with `IMS_enable=0`; on carriers without an ASUS MBN (such as Telcel MX
  `334-20` or Altán/BAIT `334-140`), the modem falls back to `ROW_v3` and
  does not start `IMSA (0x21)` unless an IMS-enabled MBN (e.g.
  `testSIMViWiFi_v1`) is activated via QMI PDC.

- **Sensors (`sensors=sdsp`):** run on SLPI (`/dev/fastrpc-sdsp`) through
  `hexagonrpcd-stock-sensors@sdsp`, `hexagonrpcd@sdsp` and `steinerd`, using
  `boot/tail/hexagonrpcd/socinfo` (standard `+y` top edge, no `steinerd/top`
  override needed).
- **Audio:** two WSA883x speaker amplifiers on `swr0` (`3250000.soundwire`,
  `qcom,no-clock-stop`) and WCD938x (`swr1`/`swr2`) for headset and mics.
  Topology is built from `audio/topology/ASUS-AI2202.m4` (stream gain
  capped at `0 dB` unity); UCM2 lives in `services/audio/ucm/ucm2/`
  (`conf.d/sm8475/ASUS-AI2202.conf` and `Qualcomm/sm8475/ASUS-AI2202/HiFi.conf`),
  staying within `sc8280xp.c`'s caps since mainline has no ADSP speaker
  protection.
- **Modem & IPA (`modem=dmail`):** `modem.mdt` and IPA v5.1 (`ipa_fws.*`,
  `rmnet_ipa0` / QMAP v5) are verified working with `dmail` (4G registration
  and data session up).
- **Bluetooth:** `radio-addr-bluetooth.service` assigns `hci0` its persistent
  public BD address from the SoC serial.
- **Fingerprint:** a Goodix GF3626 capacitive sensor in the power button,
  driven by `vendor`'s own `goodixfp64` app (`etc/firmware_8475`, bound into
  `firmware/goodix/` by `boot/tail/stock-firmware.conf`) through
  `gf3626-qtee-worker` and `gf3626-qtee-resident.service`
  (`boot/tail/fingerprint/sensor.conf`). The kernel side is
  linux-perpetua's `tee-fp` (`goodix,gf3626`: reset GPIO 71, IRQ GPIO 40,
  `vreg_l3j_3p0`, `wakeup-source`). The worker serves the app's files from
  `/var/lib/phonewave-fingerprint/gf3626-qtee/` under the names stock keeps
  in `/data/vendor_de/0/fpdata/`, and serves its time listener (0x0b). The
  kernel skips `qseecom` on this machine, so there is no Gatekeeper for the
  app's auth tokens: the worker turns the app's token check off
  (`GF_CMD_TEST_SET_CONFIG`) and an enrollment is authorized only by
  fprintd's polkit rule and Denial's PIN-gated Settings session.
  `gatekeeper=qseecom` and `secure-storage=qseecom` in `phone.conf` would
  restore the check once `qseecom` runs here.
- **Fingerprint wake:** with `Contact=sensor` the worker keeps the sensor
  armed while the phone is locked: Denial keeps the fingerprint offered with
  the screen off, and a match there wakes the outputs and unlocks, so no
  Denial or libfprint hook is needed. Across suspend the helper passes
  libfprint's suspend to the worker, which leaves the sensor powered and
  armed (`tee-fp` keeps it powered and makes its IRQ a wake source, GPIO 40
  through the PDC); the touch wakes the phone and, on resume, the worker
  reads the pending interrupt. A finger lifted before the phone resumes
  gets a retry.
