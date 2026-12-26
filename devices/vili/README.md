# Xiaomi 11T Pro (vili)

Model 2107113SG (SKU `viligl`, internal project `k3s`), Qualcomm SM8350
(Snapdragon 888). The kernel is linux-perpetua's `vili` device
(`arch/arm64/boot/dts/qcom/sm8350-xiaomi-vili.dts`). What works and what does
not is in [FEATURES.md](../../FEATURES.md).

## Boot chain

Android 13 (MIUI 14 EEA `V14.0.18.0.TKDEUXM`) on a 5.4 kernel: `boot` (Android
boot header version 3, kernel and generic ramdisk), `vendor_boot` (vendor
ramdisk, device tree), `dtbo`. There is no `init_boot` partition, so the early
userspace every phone shares rides in `boot` as its ramdisk; the bootloader
passes it after `vendor_boot`'s ramdisk, and the kernel's FDT handoff replaces
the stock tree (`stock-compatible = "qcom,lahaina-mtp"`, discriminated by
`androidboot.product.hardware.sku=viligl` / `viliin` / `vilijp` / `vili`). The
modules, firmware and `boot/tail/` follow the ramdisk, in the filesystem
`image/boot-tail` packs.

## Build

The vault, `${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/vili`,
holds what is not public:

- `stock/boot.img`, the phone's own boot image, the template of the v3 header
  and AVB footer;
- `firmware/tail/` with `tail.sha256`: the Adreno 660 firmware (`a660_sqe.fw`,
  `a660_gmu.bin`, `a660_zap.mbn`), IPA (`ipa_fws.mbn`), Iris VPU
  (`vpu20_4v.mbn`), WCN6855 hw1.1 Wi-Fi (`ath11k/WCN6855/hw1.1/*`),
  Bluetooth (`qca/hpbtfw10.tlv`, `qca/hpnv10.bin`), FPC1542 fingerprint TA
  (`fpc/fpccet.elf`), and Cirrus Logic CS35L41 Rev B2 Halo DSP protection
  firmware and tunings (`cirrus/cs35l41-dsp1-spk-prot-vili.wmfw`,
  `cirrus/cs35l41-dsp1-spk-prot-vili-left.bin`,
  `cirrus/cs35l41-dsp1-spk-prot-vili-right.bin`), laid out as the tail's
  `firmware/`. The build stops without them.

    boot/build-boot.sh RELEASE boot-vili.img

RELEASE is a linux-perpetua-build release for `vili`. To try the image in RAM
without writing anything to the phone:

    adb reboot bootloader
    fastboot boot boot-vili.img

## Install

`_b` is the active slot: the phone starts Phonewave from it at every boot, with
no Android beside it. The image goes on its `boot` partition with `fastboot
flash boot_b boot-vili.img`, or from the running system by writing
`/dev/disk/by-partlabel/boot_b` and rebooting at once (the running system
mounts its tail from that partition). Never write `_a`, and never switch the
active slot without checking every partition first (`tools/phone-slot-check`).
The root and the rest follow `image/README.md`.

Never write: slot `_a` partitions, the partition table, or `persist`,
`modemst1`, `modemst2`, `fsg` and `fsc`, which hold the phone's calibration
and radio data.

## Notes

- The ADSP, CDSP, SLPI and modem run from the phone's own `modem` partition
  (`boot/tail/stock-firmware.conf`); the GPU zap shader, IPA and video
  firmware sit beside them in `qcom/sm8350/xiaomi/vili`.
- Display: CSOT 1080x2400 120 Hz AMOLED (`csot,nt37705-vili`) over single-slice
  DSC command-mode DSI0 with big-endian 12-bit DCS backlight.
- Touch: STMicroelectronics FTS SPI (`st,fts-spi` on SPI11, 16-bit coordinate
  format, 10800x24000 reported range) linked to the display panel for low-power
  double tap to wake (`KEY_WAKEUP` on `stfts_spi Gesture`).
- Wireless: WCN6855 hw1.1 (QCA6490 rev 1.1) on PCIe0 (Gen2 max-link-speed) and
  UART18 (4-wire CTS/RTS/TX/RX). Firmware reports an all-zero Wi-Fi MAC;
  `radio-addr` assigns deterministic Wi-Fi and Bluetooth addresses from the SoC
  serial number.
- Audio: WCD938x codec over Bolero v2.1 (`rxmacro`/`txmacro`/`vamacro` and
  SoundWire v1.6.0 `swr1`/`swr2` with `qcom,qcm6490-lpassaudiocc` CGCR resets)
  for the built-in microphones (`AMIC1` primary bottom mic, `AMIC5` top mic,
  `AMIC4` back mic), plus two Cirrus Logic CS35L41 Rev B2 speaker amplifiers
  on I2C8 with shared reset GPIO 15 over `TERTIARY_TDM_RX_0` (48 kHz 24-bit in
  32-bit slots, 8 slots at 12.288 MHz) via `qcom,sm8250-sndcard`. On boot
  `cs35l41-protection@controlC0` (`services/audio/cs35l41-protection`, set by
  the tail's `cs35l41-protection.conf`) loads the stock Halo DSP protection
  firmware with factory speaker calibration from `persist` and gates
  `/run/vili-speakers/ready`
  for `alsa-ucm-phonewave` (`sm8250/Xiaomi 11T Pro`, stereo `Speaker` and
  `Earpiece` profiles plus `Voice Call` over the QDSP6 voice services: the
  `VoiceMMode1` front end, PCM 3, which callaudio holds prepared for the call
  (`CallPCM`), routed to `TERTIARY_TDM_RX_0` and from `TX_CODEC_DMA_TX_3`
  (`AMIC1`), with `VoiceMMode1 Playback Volume` and `Capture Switch`; needs
  linux-perpetua's `q6voice` with those controls, and `callaudio.service` is
  restarted once the speakers are ready).
- Modem: Qualcomm X60 (`mpss`, `rmtfs_mem` 4 MiB aligned in `0x0..0xdfffffff`)
  and IPA v4.9 (`boot/tail/dmail/device.toml`: embedded iface 1, `rx = 2`,
  `tx = 20`, plus `[ims]` stock properties for VoLTE) managed by `dmail`.
- Video decode: `qcom-iris` (`aa00000.video-codec`) with the stock 4-pipe
  `vpu20_4v.mbn` firmware (`H.264`, `HEVC`, `VP9`, including 4K and 10-bit
  `HEVC`).
- Haptics: PM8350B HAP520_HV LRA (`qcom,pm8350b-haptics`, `qcom-spmi-haptics`)
  through `hapticd`.
- NFC: NXP SN110T NCI 2.0 (`nxp-nci_i2c` on I2C15 at `0x28`, `nfc0`).
- Battery: 2S 5000 mAh pack (`k3s_5000mah`) reported through ADSP PMIC GLINK
  using Xiaomi's SM8350 property layout.
- Sensors run on the SLPI (`fastrpc-sdsp`); `boot/tail/` turns on
  `hexagonrpcd@sdsp.service` with `hexagonrpcd/socinfo/` (`lsm6dso` accel/gyro,
  `ak0991x` magnetometer, `tcs3701` ambient light, `bosch_bmp285` barometer).
- Fingerprint and hardware Gatekeeper: side power-button FPC1542 capacitive
  sensor (`fpc,fpc1542`, `/dev/tee_fp`) driven by `fpc-qtee-resident.service`
  and `fpc/fpccet.elf` over QTEE (`Contact=sensor`), paired with `keymaster64`
  hardware Gatekeeper over `/dev/qseecom_app` (`qseecom-secure-storage.service`
  and `qseecom-gatekeeper.socket`).
- Encryption: the home's key is sealed in TrustZone (`keymint=qcom-qseecom`,
  `boot/tail/keymint.conf`) and file contents go through the UFS inline
  crypto engine, which needs a kernel that describes it (646 or later).
- Cameras: SM8350 Titan 580 CAMSS/CCI/CAMCC with PM8008 (`pm8008i@8`, no IRQ)
  driving all four sensors through `braun` (`boot/tail/braun/`): 1x main
  `s5khm2` (4000x3000 9-in-1 binned, 3-trio C-PHY on `csiphy2` + `dw9800v`
  focus), 0.6x ultrawide `imx355` (3280x2464 on `csiphy1`), 2x telemacro
  `s5k5e9` (2592x1944 2-lane D-PHY on `csiphy0` + `dw9800v` focus), and front
  `ov16a1q` (2304x1728 binned on `csiphy3`).
- Suspend: allowed by `boot/tail/systemd/sleep.conf.d/`, `s2idle` default
  (`mem_sleep_default=s2idle`) with UFS `spm_lvl=5`,
  SLPI `smp2p-sleepstate`, QCE disabled for interconnect `sync_state`, and
  CS35L41 IRQ pull-ups (`gpio44`/`gpio79`); DDR (`0xd4`), ADSP, SLPI island,
  CDSP, and modem all sleep cleanly across RTC-woken `s2idle` cycles (`cxsd`
  and `aosd` remain 0).
- Cooling: SM8350 TSENS CPU/GPU cooling (`cpufreq-cpu0/4/7` from 90 C,
  `devfreq-3d00000.gpu` from 85 C) plus `pmk8350_vadc` and `pmk8350_adc_tm`
  wiring all 8 stock board thermistors and 3 PMIC die-temp channels (`pm8350`,
  `pm8350b`, `pmr735a`); `quiet-thermal` throttles `cpu4..7` + `gpu` from 47 C
  and all CPUs + `gpu` from 52 C, `xo-thermal` throttles all CPUs + `gpu` from
  78 C (critical 90 C), and `pm8350-thermal` throttles `cpu4..7` + `gpu` from
  95 C.
- IR blaster: `ir-spi` on SPI1 (`984000.spi`, `gpio8..11` `qup1`, 19.2 MHz max,
  active-high MOSI, no separate regulator) exposing `/dev/lirc0` (`rc0`).
