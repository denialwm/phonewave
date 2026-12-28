# Xiaomi 17 (pudding)

Shared Phonewave image on the shared devices kernel (linux-perpetua). Android
stays on slot A, Denial runs on slot B. The phone keeps its stock Android boot
chain; the kernel replaces the bootloader's device tree with its own (FDT
handoff).

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/pudding`:
`record.md`, the add-device record; `backups/`, this unit's partition copies
(`backups/README.md`, `backups/SHA256SUMS`); `firmware/`, the GPU, WCN7860
Wi-Fi and `odm_a` audio calibration files; `survey/`, what was read from the
phone; `ssh/`, the rescue host key.

## Partitions

Only `boot_b` and `init_boot_b` are written, and each write is announced.
Slot A runs Android: write an `_a` partition only when the user asks for
it. Switch the active slot only with the user's go-ahead, each time.
Never write `vbmeta`, `dtbo`, `vendor_boot`, `bootloader`, firmware or
calibration partitions. The rollback for each partition is its stock copy in
`backups/slot-a-20261101/`; slot B holds the same build, and
`init_boot_a.img` there is the KernelSU image slot A runs.

The ABL is unlocked and accepts `fastboot flash` and `fastboot boot` with
unsigned images. There is no `fastboot fetch`: after a write, read the
partition back from rooted Android or Linux and compare hashes.
`fastboot set_active a` clears slot A's unbootable flag and resets its
retries.

Denial runs on `sda36` (GPT label `denial`), created beside Android's
`userdata` (`sda35`) using the F2FS shrink tools in `tools/repartition/`.
`/run/persist` mounts `rw,nosuid,nodev,noexec` so `goodix-secure-storage`
keeps TrustZone's `persist/data/` files canonical (preserving owner, mode and
SELinux labels for slot A Android) and commits authenticated RPMB writes for
the native Gatekeeper PIN; `persist/fingerprint/` factory calibration is
imported once read-only and never modified.

## Boot slot

Before every slot switch, run `tools/phone-slot-check` from the running
system and switch only when it reports no empty partitions and only the
expected ones (`boot`, `init_boot`) differ. On 2026-12-01 slot B was found
with twelve partitions blank, among them `imagefv_b`, `dtbo_b`,
`vendor_boot_b` and `boot_b`; the bootloader fell back to A only because
the boot image was empty. Fill such a partition from slot A's copy, read
it back, and check again. Check again after any time spent in Android.

Until slot B is marked successful, each boot of it uses one of the
bootloader's retries; with none left, the phone boots Android from slot A.
`slot-success` (`services/boot/slot-success`) marks it once Denial and SSH
have run for a minute. A fastboot write to `boot_b` or `init_boot_b` resets
slot B to seven retries and clears the mark, and boots that stop in the RAM
rescue never mark it. Before a run of test reboots, check the retries left
with `slot-success status`. `fastboot set_active b` brings slot B back, with
the user's go-ahead.

## Packaging (shared image)

`boot/build-boot.sh N [--name NAME]` builds kernel release `N` through
`linux-perpetua-build` unless it already exists, compiles the AudioReach
topology (`audio/Xiaomi-17.m4`) and voice call profile (`audio/voice.toml`),
packs the modules, GPU microcode, WCN7860 Wi-Fi firmware, Brahma Bluetooth
firmware (`brhbtfw20.tlv`, `brhbtnv20.b3e`), the assembled Qualcomm QFS4008
fingerprint trusted app (`firmware/qfp/fp_qcom_v1.elf`, extracted from stock
`modem_a.img`) and `boot/tail/` into an erofs tail (`image/boot-tail`), and
writes `boot-NAME.img` into the vault's `boot/` directory on the stock
`boot_a.img` template. The boot userspace is the shared `init_boot.img`
(`image/init-boot`).

The ADSP, CDSP, IPA, modem, GPU zap shader, Iris video firmware
(`vpu40_2v.mbn`), CS35L43 speaker protection firmware and BU24619 telephoto
OIS firmware are not copied into the tail: `boot/tail/stock-firmware.conf`
mounts the phone's own `modem`, `modemfirmware`, `super/vendor_a` and
`super/odm_a` partitions read-only at boot (falling back to `_b` if `_a` is
absent) and checks the tested `OS3.0.335.0.XPCEUXM` hashes in
`boot/tail/stock-firmware.sha256`.

`boot/tail/denial/front-camera.json`, `screen-corners.json`,
`fingerprint.json` and `ambient-display.json` carry the 1220x2656 panel's
punch-hole camera position, corner radius, under-display ultrasonic sensor
circle (centre 610, 1970, radius 110 px, from stock overlays) and always-on
display profile for Denial's status bar, island and lock screen. The camera's
height, 84, is where the island covers it on the phone; the stock overlay says
75. `settings.json` there makes the island 115%, which covers the camera.

## Display, touch and always-on display

The Xiaomi P3 42 02 0a OLED (`panel-xiaomi-pudding-p3`) is a Video Hybrid
Mode (VHM) panel with full-frame DDIC GRAM, DSC 1.2, VRR EDID and seamless
120/60/48/30 Hz refresh-rate switching. When `ambient` is set on
`/sys/module/panel_xiaomi_pudding_p3/parameters/ambient`, blanking sends
the stock `sticky_still_en` (`0xa9` batch setting `0x18=0x01`) while video
is streaming and waits `idle_settle_ms` (default 150 ms) so the panel
latches the lock screen's always-on picture into GRAM and keeps refreshing
it (stepping down via its init tables to 1 Hz) while the DSI link and
display hardware power down. The panel uses normal `0x51` brightness in
self-refresh, so Denial's backlight fade to `brightness` (default 35 /
`0x0023`, stock `mi,doze-lbm-dbv-level`, adjustable across
`brightness_range` `[15, 412]` up to stock `mi,doze-hbm-dbv-level` ~31 nit)
stays undisturbed across the blank.
On each minute redraw, the driver exits `sticky_still` in `prepare` before
video starts while keeping touch followers suppressed in their screen-off
state, then latches the updated frame back into GRAM on blank; clearing
`ambient` wakes touch and resumes normal display. The shared image copies
`boot/tail/denial/ambient-display.json` to `/etc/denial` and lets the
`video` group write the `ambient` parameter.

The Synaptics S3910 touch controller (`synaptics-tcm-spi`) runs Xiaomi's THP
firmware at 265 Hz, reconstructing touches from raw capacitive frames with
stabilized tap/swipe discrimination and lift-off release. While the screen is
off or in AOD, the driver enters TouchComm low-power gesture mode (`DC
0xfe=1, 0xd4=1, 0x09=1`) and decodes 48-bit `GESTURE_DATA` reports for double
tap and under-display fingerprint touch (FOD `0x80`/`0x83` down, `0x81` up),
handing off cleanly to active THP touch on wake.

## Charging

`xiaomi_mca_charger` (over ADSP PMIC GLINK) and `sc8585_charger` drive Phase
2A fast charging: 9 V USB-PD negotiation (~14.1 W input / ~13 W into the
battery on a 45 W PD brick) and USB-A DCP/HVDCP fallback (~7.8 W on a
OnePlus adapter) with the SC8585 in passive OVP pass-through (`OVPGATE=1`,
`CHG_EN=0`, 14 V `VUSB_OVP`) and hard 4.50 V FV / thermal caps. Setting
`xiaomi_mca_charger.read_only=1` keeps the charger driver in read-only
dry-run mode for diagnostics. Phase 2B (40-100 W SC8585 PPS direct charge
pump) is not implemented yet.

## Cameras and OIS

All four sensors run upright (`rotation = <270>` rear, `<90>` front) through
SM8850 CAMSS/CCI and `braun` (`boot/tail/braun/`):

- Main 1x: Sunny `ovx9500` (4096x3072 RAW10 @ 30 fps over 3-trio C-PHY with
  MIPI EPD disabled `0x4840=0x10`), `ak7316` focus motor, and AKM AK7323 OIS.
- Telephoto 2.61x (60 mm eq): Sunny `s5kjn5` (`xiaomi,pudding-s5kjn5`, Sunny
  `0x2006`/`0x2003` tables, 4096x3072 @ 30 fps), `gt9764v` focus motor, and
  ROHM BU24619 OIS.
- Ultrawide 0.74x: Sunny `ov50m40`, fixed focus.
- Front: Sunny `ov50m40`, `aw86016csr` focus motor.

Wide OIS (`ak7323`) is controlled strictly through the ADSP QSH sensor hub
(`Xiaomi ois_manager`, SUID `AKMOISMANAGER001`) over QRTR/QMI from `braun`
(`boot/tail/braun/ovx9500.toml`). Never enable `&i2c12` in Linux DT or touch
the AK7323 over raw I2C: the ADSP owns that bus and raw writes can corrupt
the AK7323's internal NVM.

Telephoto OIS (`rohm,bu24619` on `&cci0_i2c0 @0x3c`) uses volatile SRAM only
(zero NVM), loading Sunny or Ofilm firmware bind-mounted from `odm_a` (pinned
in `stock-firmware.sha256`), reading factory calibration read-only from the
`at24` EEPROM at `0x54`, and soft-parking over 80 ms before power-off. Both
OIS modules share the `LSM6DSV` OIS gyro SPI bus, so `braun`'s `OisArbiter`
enforces mutual exclusion across lens switches.

## Wi-Fi and Bluetooth

The Wi-Fi/BT chip is Qualcomm's WCN7860 ("peach", PCI `17cb:110e`) on PCIe0,
run by `ath12k` behind the WCN7850 power sequencer. `boot/build-boot.sh`
stages the firmware and `bd_p3gl.elf` global board data into
`ath12k/WCN7860/hw2.0/`. `radio-addr` reads the MAC from read-only persist
(`wlan/wlan_mac.bin`) and gives the Bluetooth controller its address.

The Bluetooth half runs on `hci_qca` over SE18 (`ttyHS1`). Xiaomi's stock
`bluetooth_a` carries Brahma firmware (`brhbtfw20.tlv`) and board `0x3e` RF
settings (`brhbtnv20.b3e`); with generic `brhbtnv20.bin` the receiver is
roughly 50 dB deaf. `boot/build-boot.sh` extracts and verifies both from the
stock `bluetooth_a.img` backup.

## Haptics, ADSP and sensors

The PMIH0108 HAP530 drives the LRA through `qcom-spmi-haptics` with stock
settings (`vmax` 1250 mV, LRA period 5715 us), handled by `hapticd`.

`boot/tail/phone.conf` enables `sensors=adsp` and `audio-pd=adsp`:
`hexagonrpcd@adsp` serves Xiaomi's sensor configs from read-only `odm_a`,
`steinerd` drives the accelerometer, gyroscope, magnetometer, light,
proximity and pressure sensors, and `adsprpcd_audiopd` serves stock ADSP
audio libraries (including Fluence voice ECNS) from the `dsp` partition.

## NPU (CDSP)

The kernel boots the Hexagon v81 compute DSP (`remoteproc_cdsp`) at start from
`cdsp.mdt` and `cdsp_dtb.mdt` (`CDSP.HT.3.2-00895-KAANAPALI-1`) on the stock
`modem` partition (`OS3.0.335.0.XPCEUXM`, pinned in
`boot/tail/stock-firmware.sha256`), exposing `/dev/fastrpc-cdsp` and
`/dev/fastrpc-cdsp-secure`.

`fastrpc-dsp-partition.service` mounts the read-only `dsp` partition (`dsp_b`,
identical to `dsp_a`, with fallback to `dsp_a` if the booted slot's `dsp`
partition is blank) at `/run/dsp`; `/run/dsp/cdsp/` carries the matching
Hexagon v81 FastRPC shells (`fastrpc_shell_3`, `fastrpc_shell_unsigned_3`) and
runtime libraries (`libc++.so.1`, `libc++abi.so.1`, sysmon skels).

Installing the `fastrpc` package (`services/dsp/fastrpc`) installs `cdsprpcd`,
`libcdsprpc.so`, `/usr/lib/rfsa/adsp -> /usr/share/qcom/phonewave/dsp/cdsp`,
the `fastrpc` group and `61-fastrpc-cdsp.rules`, applying permissions on
`/dev/fastrpc-cdsp` and `/dev/dma_heap/system` and starting `cdsprpcd.service`
for unsigned FastRPC processes and QNN HTP v81 workloads (`npud`, `qnn-conv`).

## Speakers, microphones and voice calls

Two Cirrus CS35L43 amplifiers sit on `PRIMARY_MI2S_RX`: the top one (`T`,
i2c `0x42`) on the left channel, the bottom one (`B`, `0x40`) on the right.
GPIO 174, the top amplifier's receiver switch, stays low. Each amplifier
runs stock Halo DSP speaker protection (`cs35l43-dsp1-spk-prot` bind-mounted
from `odm_a`) with factory calibration read from read-only `/run/persist` by
`boot/tail/libexec/pudding-speakers` (`pudding-speakers.service`).

The WCD9395 codec over SoundWire (`swr1`/`swr2`) carries the three
microphones (`AMIC1`, `AMIC4`, `AMIC3`) on `TX_CODEC_DMA_TX_3`. The shared
UCM profile `kaanapali/Xiaomi-17` (`services/audio/ucm`) covers `HiFi`
(speakers, DisplayPort audio, `Mic1`-`Mic3`) and `Voice Call` (earpiece at
stock top-amp gain with bottom muted, speakerphone, and `AMIC1`).

The voice call profile (`audio/voice.toml` -> `Xiaomi-17-voice.bin`) is
generated from `odm_a`'s `Mi_acdb_cal.acdb`, rewriting stock's
`MODULE_ID_TDM_SINK` endpoint (`0x437f`) to `MODULE_ID_I2S_SINK` for
`PRIMARY_MI2S_RX` (48 kHz, 16-bit stereo).

## Modem

`boot/tail/phone.conf` enables `modem=dmail`, with IPA endpoints in
`boot/tail/dmail/device.toml` (AP to modem 2, modem to AP 24). `rmtfs`
serves the phone's EFS read-only from the stock partitions.

Leave a running modem alone: stopping it and restarting it on SM8850 resets
the phone, as on the RedMagic 11 Pro. After a forced reset, empty files in
`/var/lib/tqftpserv` can stall modem start; moving empty files aside lets it
finish.

## Fingerprint

The under-display ultrasonic sensor is Qualcomm's 3D Sonic QFS4008
(`qcom,qfs4008` in `kaanapali-xiaomi-pudding.dts`, powered by `vreg_l9b_3p3`
and `vreg_l10b_1p8` with IRQ on `gpio99` behind `drivers/misc/tee-fp.c`); its
SPI bus stays owned by QTEE (`fp_qcom_v1`).

`fprintd` runs on `fingerprint-phonewave` (`services/fingerprint/qfp`):

- `boot/tail/fingerprint/sensor.conf` selects `Worker=qfp`, `Contact=touch`,
  `Warm=true`, `Templates=5`, `Firmware=firmware/qfp/fp_qcom_v1.elf` and
  `[Calibration]` `Partition=persist` `Files=fingerprint/`.
- `phonewave-fingerprint-calibration.service` imports the 80 BGE calibration
  files from `persist`'s `fingerprint/` once into
  `/var/lib/phonewave-fingerprint/calibration` read-only; `qfp-worker`'s
  confined Legacy FS (`0x0a`) listener rejects every write, unlink, rename or
  mkdir against calibration with `EROFS`, leaving `persist/fingerprint/`
  untouched.
- Linux templates are stored separately under user `"941003"` in
  `/var/lib/phonewave-fingerprint/templates` (`contents.dat` and
  `941003_<id>_0.QFS`), isolated from Android's enrollments on slot A.
- `boot/tail/phone.conf` enables `secure-storage=goodix`,
  `gatekeeper=goodix` and `keymint=qcom` for the TrustZone OneKeyMint
  Gatekeeper PIN, disk-key KeyMint (`qcom-onekm-keymint-disk`; needs no
  `keymint.conf` so Android's OS/patch levels stay untouched) and canonical
  `persist/data/` + authenticated RPMB commits (RPMB key programming
  permanently denied).
- With ext4 `encrypt,stable_inodes` and `inlinecrypt` on `sda36`,
  `phonewave-encryption` seals the fscrypt key for home, Droidloom and system
  stores under TrustZone KeyMint + Gatekeeper (`fscrypt: AES-256-XTS using
  blk-crypto (native)` via the UFS ICE, 64 keyslots) with an optional
  48-digit recovery key.
- After a rejected finger, `qfp-worker` stays warm for 5 s on
  `/run/phonewave-fingerprint/verify.sock` so retries skip the ~1.2 s BGE
  calibration reload.
- Screen-off and AOD fingerprint unlock uses the S3910 TouchComm FOD gesture
  wake path (`synaptics-tcm-spi`) so touching the sensor circle wakes the
  sensor and unlocks directly without pressing the power key first.
