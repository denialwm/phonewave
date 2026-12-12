# Google Pixel 5a (barbet)

Qualcomm SM7250 (Snapdragon 765G), 6.34-inch 1080x2400 Samsung SOFEF01 at
60 Hz, ST FTS touchscreen, TI DRV2624 haptics, UFS storage. The WCN3990 Wi-Fi
and Bluetooth sit behind the modem; the RT5514P DSP and the TAS2562 pair
carry the microphones and the speakers.

The phone runs linux-perpetua from slot B. The bootloader uses a version 2
boot image with the kernel, the ramdisk and the device tree in the boot
partition; init_boot is not used. The kernel carries its own Barbet tree and
hands the bootloader's Google tree over to it. Slot A keeps stock Android and
is never written.

## Boot image

`build-boot.sh N` builds release `devices-N-barbet` unless it already exists,
packs its modules and `boot/tail/` with `image/boot-tail`, writes the shared
early userspace with `image/init-boot --ramdisk`, and packs the result with
linux-perpetua's `devices/boot/android-v2`.

```sh
devices/barbet/boot/build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
```

The vault's `barbet/backups/boot_b.img` is the verified working image whose
version 2 header, command line and AVB properties are the template. The
output goes to `$PHONEWAVE_VAULT/barbet/boot/boot-NAME.img` and is never
rewritten: take a new name for every image.

`android-v2` keeps the template's header and unsigned AVB footer and replaces
the kernel, ramdisk and DTB. The template's kernel is an LZ4 frame, so the
built Image is recompressed with the template's settings and its arm64
`text_offset` becomes the template's `0x80000`. `--tail` writes the
`image/boot-tail` filesystem at the page after the DTB; the early userspace
finds it from the kernel, ramdisk and DTB sizes in the header.

## Installing

From fastboot, or from the rescue's fastboot over USB:

```sh
fastboot flash boot_b boot-N.img
```

The boot userspace is the shared rescue from `image/init-boot`, so it can
also write the root image; `image/README.md` describes that step.

## Firmware

The phone keeps its firmware in two places. The modem's files are in the
booted slot's `modem` partition (vfat, `image/`), the same files the modem
itself runs. The ADSP, the WLAN firmware the modem boots, the RT5514P DSP
blobs and the WCN3990 patch/NVM are in `vendor_a` inside `super`, which no
early mount reaches.

`boot/tail/stock-firmware.conf` names the modem partition, its folder and
the kernel's `.../modem/` target; `image/stock-firmware` mounts it read-only
and binds it there. Its `stock-firmware.sha256` is the tested release's
hashes. The rest comes from the vault at image build time, because those
files have no partition the early userspace can mount. `build-boot.sh`
checks the vault's `SHA256SUMS`, lays the files out where the kernel and
tqftpserv look, and builds ath10k's board file from the phone's own
calibration.

| Files | Comes from | In the tail |
| --- | --- | --- |
| `modem.mdt`, `modem.b00`–`modem.b34` | the booted slot's `modem` partition, `image/` | `firmware/qcom/sm7250/google/barbet/modem/`, bound at boot |
| `adsp.mdt`, `adsp.b00`–`adsp.b33` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/adsp/` |
| `wlanmdsp.mbn`, `wlanmdsp.otaupdate`, `bdwlan.bin` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/adsp/`, where tqftpserv finds them beside the ADSP's files |
| `bdwlan-barbet.bin` | `vendor_a/firmware/`, through the vault | ath10k's `board.bin` and the generated `board-2.bin`, under `ath10k/WCN3990/hw1.0/barbet/` |
| `rt5514p_dsp_fw{1..4}.bin` | `vendor_a/firmware/`, through the vault | the tail root, because the codec requests them by bare name |
| `crbtfw32.tlv`, `crnv32.bin`, `crnv32u.bin` | `vendor_a/firmware/`, through the vault | `firmware/qca/` |

ath10k asks for `hw1.0/barbet/<file>` first and falls back to `hw1.0/<file>`
(`ath10k_fetch_fw_file()`), so its `firmware-5.bin` is the image's
linux-firmware copy and the tail carries only the board data.

The modem's `image/` folder is 99,411,980 bytes; the vendor set the tail
carries is about 28.5 MiB in 47 files. The modules and the tail
units are added to that. The `boot_b` partition is 96 MiB (100,663,296
bytes); `android-v2` refuses an image that does not fit.

The ADSP stays offline at boot because the kernel's `qcom,sm7250-adsp-pas`
resource sets `.auto_boot = false` (`drivers/remoteproc/qcom_q6v5_pas.c`),
and no unit starts it yet. It must start only after the modem has booted the
WLAN firmware, so the order belongs to the modem service; that is
[issue #10](https://github.com/denialwm/phonewave/issues/10). The same issue
covers Bluetooth, which answers only after the WLAN has powered the combo
chip.

## Audio

The speakers are the TAS2562 pair on QUIN TDM RX; the microphone is the
RT5514P on PRIMARY TDM TX, mono at 32 kHz. The ADSP supplies the `q6afecc`
clock the card needs, so it must run before the card registers. The route is
the verified one:

```text
QUIN_TDM_RX_0 Audio Mixer MultiMedia2  on   # playback, hw:0,1
MultiMedia1 Mixer PRIMARY_TDM_TX_0     on   # capture, hw:0,0
ASI1 Sel                               Left
Amp Gain Volume                        16
Digital Volume Control                 90
Stereo1 DMIC Mux                       DMIC1
Sto1 ADC MIXL DMIC Switch              on
ADC1 Capture Volume                    23
```

It is a UCM profile, `services/audio/ucm/ucm2/Qualcomm/sm7250/barbet`,
selected by the card's `sm7250` driver and `barbet` name. WirePlumber applies
it; the ALSA restore units must not write a different saved route over it,
so the tail carries a drop-in that keeps only `alsa-restore.service`'s store
at shutdown.

The ADSP is not started yet (issue #10), so this image has no `barbet` card
until that order lands. Microphone capture also carried a DC offset in the
bring-up.

## Sensors

The LSM6DSR accelerometer and gyroscope, TCS3701 ambient light and
proximity, MMC56X3X magnetometer and ICP101XX pressure sensor run on the
ADSP's sensor process, served by the shared `hexagonrpcd`. The tail turns
the service on, asks for the registry to be generated from the vendor's
sensor JSONs, carries the ADSP's platform attributes, and names the screen's
top axis for steinerd. steinerd serves `org.steinerd.Sensors1`; Denial takes
rotation and brightness from it. See `devices/barbet/sensors/README.md`.

## Bluetooth

The controller is the WCN3990 behind the modem. The ROM answers the version
request with the WCN3991 form, so the device tree uses that protocol and the
WCN3990 patch/NVM (`qca/crbtfw32.tlv`, `qca/crnv32.bin`, `qca/crnv32u.bin`).

Those three files are the phone's own copies from `vendor_a/firmware/`, not
linux-firmware's: they differ in size and hash from the files of the same
name in linux-firmware, and the controller needs the set that matches this
ROM. `build-boot.sh` takes them from the vault, which is populated from the
phone's `vendor_a`.

The controller answers only after the WLAN firmware has powered the combo
chip, so the boot-time serdev probe fails. The kernel disables the QCA
in-band-sleep handshake for this board; with it enabled, standard HCI
commands time out and the controller dumps, taking the shared Wi-Fi with it.
The rebind that would bring Bluetooth up after Wi-Fi is part of issue #10,
so no device script ships here.

## Fingerprint

The rear reader is an FPC1020-family sensor whose SPI bus TrustZone owns.
Linux never touches the bus: the kernel driver (linux-perpetua's
`fpc-qsee`, PR #87) resets the module (GPIO 16), waits for its interrupt
(GPIO 112), loads the phone's own `fpctzappfingerprint.mbn` through
QSEECOM, and relays command frames between one worker and the trusted
application. The worker behind fprintd (`fingerprint-phonewave`'s
`fpc-qsee/fpc-worker`) serves the application's file-service callbacks on the
kernel's second node and drives the biometric API. It answers both host
services the application uses: the plain file service (listener `0xa`) and
the GlobalPlatform secure-file service (`0x7000`, 504 KiB) through which
the template database is stored and loaded.

The boot image tail carries what the stock system used for the sensor:
the signed `fpctzappfingerprint` split image, `fingerprint/sensor.conf`
naming `fpc` for the helper, and Denial's `denial/fingerprint.json`. The
fprintd drop-in allows the worker's two device nodes.

For kernel testing, `boot/swap-kernel.sh` replaces the kernel inside a
working boot image while keeping the tail byte for byte (the packer
builds a fresh image without the tail), and re-signs the AVB hash with
the template's parameters.

To test: boot with the tail and the `fingerprint-phonewave` package, then
`fprintd-list <user>` (discovery), `fprintd-enroll <user>` (capture
stages; `dmesg | grep fpc` shows the application start and its build
info), and `fprintd-verify <user>`. Enrollment (eight presses), verify,
delete and the template database all work, and a finger enrolled from
Denial's settings unlocks the phone after a reboot: the worker stores the
database through the GPFS listener after every enrollment and delete, and
reloads it each run.

The application files templates under an active fingerprint set that lives
only in its memory (biometric command 9 selects it; 8 is the delete), and
list, identify and delete see only that set. A reloaded application starts
on 0xffffffff, so the worker selects set 0 after every database load, as
the stock HAL does for Android user 0. The GPFS listener also depends on
the kernel placing its buffer at the start of its 1 MiB pool; elsewhere
every store and load fails inside the application with -6.

The trusted application commits a template only with an authorization
token from the phone's Gatekeeper. Two root daemons provide that, and the
boot image tail enables both:

- `qsee-rpmbd` serves `/dev/qsee_rpmb`, the kernel's bridge to the QSEE
  RPMB listener (0x2000) through which the keymaster64 trusted
  application reaches its RPMB-backed store. The frames go to the UFS
  RPMB well-known LUN over SG_IO. The proxy answers every request, even
  a failed one: a request left hanging makes the secure world give up
  and take the phone down with it. The response frames are written
  exactly once, at the answer's +0x14.
- `fpc-hatd` answers the worker's authorization requests on
  `/run/fingerprint-enroll/enroll.sock` (the NXEA1 shape): it installs
  the wrapped auth-token key into the trusted application (at startup,
  and again per request if needed), keeps one synthetic Gatekeeper
  credential under Denial's own uid 941003 (no PIN ever crosses the
  socket), and returns the signed 69-byte token for the worker's
  challenge. It talks to keymaster64 through `/dev/qsee_app`, because
  this firmware's qcomtee application loader rejects every operation and
  userspace cannot borrow the application directly. A Denial
  fingerprint-settings session replaces the listener with its own
  short-lived broker on the same path, so that session authorizes with
  the phone's real credential; `fpc-hatd` serves the other enrollments.

The boot order matters: the RPMB bridge must serve before anything
touches the Gatekeeper store, and neither daemon restarts keymaster64 -
the bootloader loads it, and that instance works.

## Notes

- The battery gauge is voltage-derived: the percentage is an estimate, not a
  coulomb count.
- The kernel suspends (s2idle) and wakes on the RTC. Nothing suspends the
  phone on its own yet; the idle policy belongs to Denial.
- Microphone capture is mono and still partial: the RT5514P DSP loads and
  streams, but the samples carry a DC offset.
