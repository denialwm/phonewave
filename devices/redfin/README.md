# Google Pixel 5 (redfin)

Qualcomm SM7250 (Snapdragon 765G), 6.0-inch 1080x2340 Samsung S6E3HC2
command-mode DSC panel at 90 Hz, Samsung S6SY79X SPI touchscreen, TI DRV2624
haptics, UFS storage. The WCN3990 Wi-Fi and Bluetooth sit behind the modem;
the CS35L41 pair drives the stereo speakers and the RT5514P DSP carries the
microphones.

The phone has A/B slots. `boot` is a version 3 boot image carrying the kernel
and the generic ramdisk; `vendor_boot` carries the vendor ramdisk and stock
DTB, and `dtbo` the overlays, both left stock; there is no `init_boot`
partition. The kernel carries its own Redfin tree and hands the bootloader's
Google tree over to it. Slot A boots this image; slot B is unbootable on this
unit. Slot A's LineageOS `boot_a` backup is kept for recovery.

## Boot image

`build-boot.sh N` builds release `devices-N-redfin` unless it already exists,
packs its modules, firmware and `boot/tail/` with `image/boot-tail`, writes
the shared early userspace with `image/init-boot --ramdisk`, and packs the
result with linux-perpetua's `devices/boot/android-gki`.

```sh
devices/redfin/boot/build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
```

The vault's `redfin/stock/boot.img` is the stock factory boot image of the
tested release (UP1A.231105.001.B2, sha256 `e2ce2f17...`) whose version 3
header, AVB properties and LZ4-frame kernel are the template. The output
goes to `$PHONEWAVE_VAULT/redfin/boot/boot-NAME.img` and is never rewritten:
take a new name for every image.

`android-gki` keeps the template's header and unsigned AVB footer and
replaces the kernel, ramdisk and tail. The template's kernel is an LZ4 frame,
so the built Image is recompressed with the template's settings and its arm64
`text_offset` becomes the template's `0x80000`. `--ramdisk` puts the
legacy-LZ4 early userspace after the kernel (the bootloader concatenates it
after vendor_boot's legacy-LZ4 ramdisk), and `--tail` writes the
`image/boot-tail` filesystem at the next page; `image/initramfs/init` finds
it from the kernel and ramdisk sizes in the header and mounts it at
`/usr/lib/modules`.

## Installing

From fastboot, writing only `boot_a`:

```sh
fastboot flash boot_a boot-N.img
```

`vendor_boot_a` and `dtbo_a` stay stock. `backups/boot_a.img` restores the
LineageOS boot image, not Android's `userdata`.

## Firmware

The phone keeps its firmware in two places. The modem's files are in the
booted slot's `modem` partition (vfat, `image/`), the same files the modem
itself runs; the rest is in `vendor_a` inside `super`, which no early mount
reaches.

`boot/tail/stock-firmware.conf` names the modem partition, its folder and
the kernel's `.../modem/` target; `image/stock-firmware` mounts it read-only
and binds it there. Its `stock-firmware.sha256` holds the hashes of the
tested release (UP1A.231105.001.B2, baseband g7250-00264-230619-B-10346159).
The rest comes from the vault at image build time, because those files have
no partition the early userspace can mount. `build-boot.sh` checks the
vault's `SHA256SUMS` and lays the files out where the kernel, tqftpserv,
ath10k and the IPA driver look; ath10k's board file is built from the
phone's own calibration.

| Files | Comes from | In the tail |
| --- | --- | --- |
| `modem.mdt`, `modem.b00`–`modem.b34` | the booted slot's `modem` partition, `image/` | `firmware/qcom/sm7250/google/redfin/modem/`, bound at boot |
| `adsp.mdt`, `adsp.b00`–`adsp.b35` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/redfin/adsp/` |
| `wlanmdsp.mbn`, `wlanmdsp.otaupdate`, `bdwlan.bin` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/redfin/adsp/`, where tqftpserv finds them beside the ADSP's files |
| `bdwlan-redfin.bin` | `vendor_a/firmware/`, through the vault | ath10k's `board.bin` and the generated `board-2.bin`, under `ath10k/WCN3990/hw1.0/redfin/` |
| `rt5514p_dsp_fw{1..4}.bin`, `rt5514_dsp_fw{1..4}.bin` | `vendor_a/firmware/`, through the vault | the tail root, because the codec requests them by bare name |
| `crbtfw32.tlv`, `crnv32.bin`, `crnv32u.bin` | `vendor_a/firmware/`, through the vault | `firmware/qca/` |
| `a650_sqe.fw`, `a650_gmu.bin`, `a620_zap.mdt`, `a620_zap.b00`–`a620_zap.b02` | `vendor_a/firmware/`, through the vault | `firmware/qcom/`, the GPU's microcode and the board's zap shader |
| `ipa_fws.mdt`, `ipa_fws.b00`–`ipa_fws.b04`, `ipa_fws.elf` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/redfin/`, which the IPA driver loads itself |
| `fpctzappfingerprint.mbn` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/redfin/`, where `fpc-qsee` and the helper load it |
| `cs35l41*.wmfw`, `cs35l41*.bin`, `R-cs35l41*.bin` | `vendor_a/firmware/`, through the vault | `firmware/` at bare names, with lowercase aliases for wm_adsp |
| `firmware-5.bin` | the phone's stock copy, through the vault | `ath10k/WCN3990/hw1.0/` |
| `regulatory.db`, `regulatory.db.p7s` | the phone's stock copy, through the vault | `firmware/` |

The image carries no linux-firmware, so the tail holds every file the kernel
asks for. The IPA driver is built as a module, as on barbet, so it probes
after the early userspace has mounted the tail and set the firmware path.
Without the GPU's microcode and zap shader the GPU does not start
and Denial has no screen: the GPU is an Adreno 620 whose driver loads
`a650_sqe.fw`/`a650_gmu.bin` and the board's `a620_zap.mdt`. ath10k asks for
`hw1.0/redfin/<file>` first and falls back to `hw1.0/<file>`
(`ath10k_fetch_fw_file()`), so the board data sits under `redfin/` and
`firmware-5.bin` beside it.

The modem's `image/` folder is 152,525,764 bytes; the vendor set the tail
carries is about 26 MiB. The modules and the tail units are added to that
(about 30 MiB packed). The `boot` partition is 96 MiB (100,663,296 bytes);
`android-gki` refuses an image that does not fit.

The tail turns on dmail, whose `modem-setup` starts `rmtfs` and `tqftpserv`
and then the modem, which boots the WLAN firmware: without it there is no
`wlan0`. `dmail/device.toml` names the SM7250 IPA v4.7's data endpoints
(AP_MODEM_RX 16, AP_MODEM_TX 2, the same as barbet).

The ADSP stays offline at boot because the kernel's `qcom,sm7250-adsp-pas`
resource sets `.auto_boot = false` (`drivers/remoteproc/qcom_q6v5_pas.c`),
and it must start only after the modem has booted the WLAN firmware. dmail's
`modem-setup` keeps that order: it stops this ADSP before it starts the
modem, then starts the ADSP once the WLAN firmware service is up, so the
sensors and the sound card come up after Wi-Fi, at boot and after every
modem restart.

## Audio

The two CS35L41 amplifiers (I2C9 0x40 left, 0x41 right) are the stereo
speakers on QUIN TDM RX; the RT5514P on PRIMARY TDM TX is the microphone,
mono at 32 kHz. The ADSP supplies the `q6afecc` clock the card needs, so it
must run before the card registers.

The amplifiers run Cirrus's speaker protection on their DSPs with the
phone's factory calibration from persist's `audio/audio.cal`, configured by
`cs35l41-protection` (`boot/tail/cs35l41-protection.conf`). The calibration
holds both amplifiers' CAL_R/CAL_STATUS/CAL_CHECKSUM/CAL_AMBIENT and stock
levels (17 analog, 817 = 0 dB), left first. The profile waits for
`/run/redfin-speakers/ready`; with the protection loaded the HiFi verb
enables `QUIN_TDM_RX_0 Audio Mixer MultiMedia2` (playback, `hw:0,1`) and
`MultiMedia1 Mixer PRIMARY_TDM_TX_0` (capture, `hw:0,0`) plus the stock
VPBR/noise-gate controls. The HiFi Speaker path keeps the left
(under-display) amplifier about 18 dB below the bottom speaker; stock's
ADSP calibration is absent here. The Voice Call verb puts VoiceMMode1
(PCM 2) on the same TDM ports and gives callaudio an Earpiece device (left
amplifier only) and a Speaker device (right amplifier only), following
stock's handset and voice-speaker paths. Both verbs live in
`services/audio/ucm/ucm2/Qualcomm/sm7250/redfin`, selected by the card's
`sm7250` driver and `redfin` name.

## Camera

The three cameras are found through the CAMSS graph: the main IMX363
(with its LC898129 focus motor) on CSIPHY0, the ultrawide IMX481 on
CSIPHY1 and the front IMX355 on CSIPHY2, each through CSIPHY -> CSID0 ->
VFE0. `boot/tail/braun/` names the IMX363 `main`, the IMX481 `ultrawide`
at 0.6x and limits the IMX363 focus sweep to 0..1023. The front camera has
no role.

The front camera hole is described in `boot/tail/denial/front-camera.json`
(`panel_width`, `panel_height`, `center_x`, `center_y`, `radius`). Denial
uses the hole to keep the status bar and shade clock clear, place the Mix
island around the corner camera, and derive the mobile app top inset
(60 logical px on redfin; 48 default).

The stock vendor tuning supplies colour matrices and 17 x 13 lens-shading
maps for all three sensors. The IMX363 main camera also carries its factory
calibration from the module's OTP in persist: the A/TL84/D65 white-balance
locus and the TL84 17 x 13 lens-shading mesh (relative response, normalized
to the centre and inverted to gains). Braun's shared sensor profiles supply
the gain models, with the IMX363 `512 / (512 - code)` and IMX481
`1024 / (1024 - code)` at 1x to 16x. The IMX481 and IMX355 override the
device-tree rotation for the right preview orientation.

## Sensors

The LSM6DSR accelerometer and gyroscope, LIS2MDL magnetometer, TCS3701
ambient light and proximity and BMP380 barometer run on the ADSP's sensor
process, served by the shared `hexagonrpcd`. The tail turns the service on,
generates the registry from the vendor's JSONs for platform MTP, carries the
ADSP's platform attributes and names the screen's top axis for steinerd.
`steinerd` serves `org.steinerd.Sensors1`; Denial takes rotation and
brightness from it. See `devices/redfin/sensors/README.md`.

## Bluetooth

The controller is the WCN3990 behind the modem. HFP runs as audio gateway
with CVSD SCO over BTFM SLIMbus; the WirePlumber drop-in exposes only the
AG role, and wideband mSBC/LC3 is not tested. The ROM
answers the version request with the WCN3991 form, so the device tree uses
that protocol and the WCN3990 patch/NVM (`qca/crbtfw32.tlv`,
`qca/crnv32.bin`, `qca/crnv32u.bin`).
Those three files are the phone's own copies from `vendor_a/firmware/`, not
linux-firmware's; the controller needs the set that matches this ROM.

## Fingerprint

The rear reader is an FPC1020-family sensor whose SPI bus TrustZone owns.
Linux never touches the bus: the kernel driver (linux-perpetua's `fpc-qsee`)
resets the module (TLMM GPIO 16), waits for its interrupt (TLMM GPIO 112),
loads the phone's own `fpctzappfingerprint.mbn` through QSEECOM, and relays
command frames between one worker and the trusted application. The worker
behind fprintd (`fingerprint-phonewave`'s `fpc-qsee-worker`) serves the
application's file-service callbacks on the kernel's second node and drives
the biometric API.

The boot image tail carries what the stock system used for the sensor: the
signed `fpctzappfingerprint.mbn` from `vendor_a/firmware/`, the tail's
`fingerprint/sensor.conf` naming `fpc-qsee` for the helper, and Denial's
`denial/fingerprint.json`. `phone.conf` turns on
`secure-storage=qseecom-rpmb` and `gatekeeper=qseecom-offsets`:

- `qseecom-secure-storage-rpmb.service` keeps keymaster64's store in RPMB
  (listener `0x2000`), while the fingerprint application's GPFS listener
  (`0x7000`) is `fpc-qsee`'s. Nothing here writes persist, so the tail
  mounts it read-only without journal replay.
- `qseecom-gatekeeper-offsets.socket` is the PIN provider at
  `/run/gatekeeper/worker.sock`; redfin's keymaster64 takes the older
  offset/length Gatekeeper commands.

The signed application is loaded from the QSEECOM heap reserved in the
device tree (`qseecom@9e000000`, 20 MiB) and handed to the SCM as the
`qseecom` memory region. `CONFIG_FPC_QSEE=m` lets the driver probe after the
early userspace has mounted the tail and its firmware path.

To test: boot with the tail and the `fingerprint-phonewave` package, then
`fprintd-list <user>` (discovery), enroll a finger from Denial's settings
(`dmesg | grep fpc` shows the application start), reboot, and unlock with it.

## Denial

The image installs Denial 0.7.12 and its apps. On redfin it runs the Impeller
GLES path (`DENIAL_NO_VULKAN=1` in
`rootfs/etc/systemd/system/denial.service.d/50-redfin.conf`): the 0.7.12
Vulkan stagecraft path still faults on the Adreno 620. The shell runs at
90 Hz, uses `front-camera.json` for the corner hole and derived top inset,
and was verified with speakers, camera cutout, quick settings blur and
wake/unlock on boot-41g. The fingerprint success ring can briefly flash red
while the ring is leaving.

## Notes

- The battery is the Pixel 5 pack on the PM7250B charger, ADC5 thermistors
  and pack EEPROM (COS profile from EEPROM, R3 OCV tables); the USB port is
  dual-role. The gauge uses QG learned health (69% on this pack), the R3
  170 mOhm internal resistance and a 1%/10 s capacity limit.
- The DRV2624 haptic actuator registers as `drv2624:haptics`.
- Suspend is s2idle (RTC and Bluetooth RX wake); the tail enables it for
  systemd (`systemd/sleep.conf.d/70-phone-sleep.conf`).
- The panel is 1080x2340 at 90 Hz (`denial/outputs.conf`).
