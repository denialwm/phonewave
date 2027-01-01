# Xiaomi MIX Flip 2 (bixi)

Support for the Xiaomi MIX Flip 2 (`2505APX7BC`, Qualcomm SM8750 / Sun) on
the shared devices kernel (`linux-perpetua`). Stock HyperOS (`OS4.0.4.0.XOHCNXM`)
remains untouched on **slot B**; Denial Mobile targets **slot A**.
The phone keeps its stock Android boot chain (`android-gki`, boot header v4,
`boot` + `init_boot` + `vendor_boot`), and the kernel replaces the
bootloader's device tree via `ARM64_FDT_HANDOFF`.

## Partitions & Safety

- Audited on live device (`OS4.0.4.0.XOHCNXM`, Android 17, Linux 6.6.118):
  all A/B boot-chain partitions (`boot`, `init_boot`, `vendor_boot`, `dtbo`,
  `vbmeta`, `vbmeta_system`, `imagefv`, `abl`, `xbl`, `xbl_config`) are
  populated and non-zero on both slots.
- **Keep slot B stock and untouched** until slot A has booted reliably and
  USB fastboot recovery is verified on a workstation.
- Never flash `vbmeta`, `dtbo`, `vendor_boot`, `abl`, `xbl`, or `persist`.

## Hardware Summary

- **SoC**: Qualcomm SM8750 (Snapdragon 8 Elite / Sun)
- **Inner display**: `xiaomi,bixi-prim-42-02-0a`, 1224x2912, 24-120 Hz DSC command mode (`syna,s3910` S3910P)
- **Cover display**: `xiaomi,bixi-sec-42-02-0a`, 1208x1392, 60/120 Hz DSC command mode (`goodix,gt9916` Goodix Berlin D)
- **Hinge**: ADSP Sensor Core fuses dual IMUs (`lsm6dsv` + `lsm6dso`) and soft hall (`ak0991x_soft_hall_0`) into `hinge_angle`/`flip_status`; `steinerd` bridges this to uinput `SW_LID` with the stock 5° close / 90° open hysteresis
- **USB-C**: USB 2.0 High-Speed only (`dwc3@a600000` capped at `high-speed`; no DisplayPort alt mode)
- **Audio**: 3x `cirrus,cs35l43` on `i2c_hub_0` (`0x40` `B`, `0x41` `TF`, `0x42` `TB`) over `SECONDARY_TDM_RX_0`, LPASS VA DMIC0..5 on `VA_CODEC_DMA_TX_0`; stock `wcd939x` is disabled (`qcom,wcd-disabled`)
- **Wi-Fi / BT**: WCN7860 (`peach_v2`, PCI `17cb:110e`), `ath12k` + `hci_qca`
- **Haptics**: `qcom-spmi-haptics` (`pmih0108`)
- **Battery & Charging**: Dual `ti,bq27z561` fuel gauges (3900 + 1265 mAh); dedicated SM8750 MCA / Southchip fast-charging drivers are tracked separately in `linux-perpetua` PR #395
- **Fingerprint**: Goodix GF3626 (Milan) side capacitive sensor on the power key; `stock-firmware.conf` already binds the stock `gfbixi` TA and `libgf_hal.so` model library, while `fingerprint/sensor.conf` waits for the unified `gf3626-qtee` worker (PR #115)
- **Modem**: SM8750 MPSS + IPA v5.5 (`qcom,sm8750-ipa`), driven by `dmail`
- **Camera**: Not supported yet (camera sensors not yet wired in the initial device tree)

## Userspace Layout

The files under `rootfs/` are **not** automatically installed into shared
phone images by `image/build`, `image/boot-tail`, or `phonewave-system`
(only UEFI images run `make install-device`, and there is currently no
`boot/tail/systemd/logind.conf.d/` or `boot/tail/udev/rules.d/` delivery path
equivalent to `phonewave-sleep.conf`'s tmpfiles copy for `sleep.conf.d/`).
They are kept here as the reference/manual-install set for `bixi`; in
particular, install `rootfs/usr/lib/systemd/logind.conf.d/bixi.conf` manually
when deploying the clamshell hinge bridge so `phonewave-system`'s shared
`70-phone-lid.conf` (`HandleLidSwitch=lock`) does not lock the session on lid
events, and install `rootfs/usr/lib/udev/rules.d/70-bixi-touchscreen.rules`
to map the inner and cover touchscreens to `DSI-1` and `DSI-2`.

- `rootfs/usr/lib/udev/rules.d/70-bixi-touchscreen.rules`: binds the inner panel (`DSI-1`) to `synaptics_tcm_touch` and the cover panel (`DSI-2`) to `Goodix Berlin Capacitive TouchScreen`.
- `rootfs/usr/lib/systemd/logind.conf.d/bixi.conf`: overrides `70-phone-lid.conf` so `systemd-logind` ignores `SW_LID` events on the clamshell foldable (handled by Denial).
- `audio/Xiaomi-MIX-Flip-2.m4`: AudioReach topology paired with `services/audio/ucm/ucm2/conf.d/sm8750/Xiaomi-MIX-Flip-2.conf` and `Qualcomm/sm8750/Xiaomi-MIX-Flip-2/HiFi.conf`.
- `boot/tail/phone.conf`: enables `modem=dmail`, `sensors=adsp`, `steinerd=at-boot`, `ufs-boot-lpm=on`, and `runtime-pm-auto=a600000.usb,88e3000.phy`.
- `boot/tail/dmail/device.toml`: SM8750 IPA v5.5 data path (`rmnet_ipa0`, embedded endpoint 1, QMAPv5) and stock `OS4.0.4.0.XOHCNXM` `[ims]` properties for VoLTE/VoNR.
- `boot/tail/stock-firmware.conf`: mounts stock `modem$slot`, `modemfirmware$slot`, and `super/odm$slot` read-only and binds DSP/IPA/modem firmware, the CS35L43 protection blobs (`cirrus/cs35l43-dsp1-spk-prot-xiaomi-bixi*`), and the GF3626 `gfbixi` TA and `libgf_hal.so` model library into `firmware/`; nothing proprietary is committed into the tail.
- `boot/tail/steinerd/light`: dual TCS3720 CRGB coefficients, inner OLED backlight leakage model, and HyperOS `OS4.0.4.0` illuminance curve for `steinerd`.
- `boot/tail/libexec/bixi-speakers` & `boot/tail/systemd/system/bixi-speakers.service`: loads Cirrus speaker protection firmware and per-unit `crus_calr.bin` calibration (`TF`, `TB`, `B`) onto all three CS35L43 amplifiers fail-closed (speakers stay muted unless all three read their calibration back).
- `boot/tail/systemd/sleep.conf.d/70-phone-sleep.conf`: enables `s2idle` suspend for this boot via `phonewave-sleep.conf` (hibernation remains off).
- `boot/tail/systemd/system/steinerd.service.d/bixi-lid.conf`: sets `STEINERD_LID=1` and allows `/dev/uinput` (`rw`) alongside the base unit's `char-rpmsg_char rw` policy (`CONFIG_INPUT_UINPUT=y` is built into the `bixi` kernel).
- `boot/build-boot.sh`: compiles `Xiaomi-MIX-Flip-2-tplg.bin`, stages vault firmware (`ath12k/WCN7860/hw2.0/`, `qca/`, `qcom/gen80000_*`, `qcom/sm8750/bixi/{gen80000_zap.mbn,vpu35_4v.mbn}`), builds `tail.erofs` via `image/boot-tail`, and packs `boot-$NAME.img` via `android-gki boot`.

## Private Vault Inputs

Stage the unit's own extracted firmware under `$PHONEWAVE_VAULT/bixi/`:

- `stock/boot-template.img`: stock `boot_a.img` (or `boot_b.img`) from `OS4.0.4.0.XOHCNXM`
- `firmware/tail/ath12k/WCN7860/hw2.0/`: WCN7860 WLAN firmware (`amss.bin` copied from stock `peach/amss20.bin` — 6,930,496 bytes, not the 7,000,128-byte hw1.0 `peach/amss.bin` — plus `aux_ucode.bin` from `aux_ucode20.elf`, `m3.bin` from `phy_ucode20.elf`, `board.bin` from `bd_o8.elf`, `regdb.bin`, and `qdss.cfg`)
- `firmware/tail/qca/`: WCN7860 Bluetooth firmware (`gngbtfw*`, `gngbtnv*`)
- `firmware/tail/qcom/`: Adreno 830 GPU (`gen80000_{sqe,gmu,aqe}.*`) and `sm8750/bixi/{gen80000_zap.mbn,vpu35_4v.mbn}`
