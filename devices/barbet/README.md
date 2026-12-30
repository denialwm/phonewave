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

The bootloader applies the phone's own `dtbo` to the DTB in the image. That
overlay fits only Google's tree: with the Barbet tree there the phone falls
back to fastboot. So the image carries Google's tree, and the kernel's
`fdt-handoff` replaces it with its own. The vault holds that tree as
`barbet/backups/stock.dtb`, the DTB inside the tested release's
`vendor_boot.img`; `build-boot.sh` checks its hash. The phone needs its stock
`dtbo`: without the overlay the tree does not name the Pixel 5a and the kernel
does not take over from it.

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
itself runs. The ADSP, the compute DSP, the WLAN firmware the modem boots,
the RT5514P DSP blobs and the WCN3990 patch/NVM are in `vendor_a` inside
`super`, which no early mount reaches.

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
| `cdsp.mdt`, `cdsp.b00`–`cdsp.b12` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/cdsp/`, started by `remoteproc-start` |
| `wlanmdsp.mbn`, `wlanmdsp.otaupdate`, `bdwlan.bin` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/adsp/`, where tqftpserv finds them beside the ADSP's files |
| `mbn/` (`mcfg_hw/`, `mcfg_sw/` and their `.dig` digests, 126 files) | `vendor_a/rfs/msm/mpss/readonly/vendor/mbn/`, through the vault | `firmware/qcom/sm7250/google/barbet/adsp/mbn/`, where tqftpserv serves the modem's `/readonly/vendor/mbn/` requests |
| `bdwlan-barbet.bin` | `vendor_a/firmware/`, through the vault | ath10k's `board.bin` and the generated `board-2.bin`, under `ath10k/WCN3990/hw1.0/barbet/` |
| `rt5514p_dsp_fw{1..4}.bin` | `vendor_a/firmware/`, through the vault | the tail root, because the codec requests them by bare name |
| `crbtfw32.tlv`, `crnv32.bin`, `crnv32u.bin` | `vendor_a/firmware/`, through the vault | `firmware/qca/` |
| `fpctzappfingerprint.mbn` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/`, where `fpc-qsee` and the helper load it |
| `a650_sqe.fw`, `a650_gmu.bin`, `a620_zap.mdt`, `a620_zap.b00`–`a620_zap.b02` | `vendor_a/firmware/`, through the vault | `firmware/qcom/`, the GPU's microcode and the board's zap shader |
| `ipa_fws.mdt`, `ipa_fws.b00`–`ipa_fws.b04`, `ipa_fws.elf` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/`, which the IPA driver loads itself |
| `venus.mdt`, `venus.b00`–`venus.b04` | `vendor_a/firmware/`, through the vault | `firmware/qcom/sm7250/google/barbet/`, for the video codec (VIDEO.IR.1.2-00068) |
| `firmware-5.bin` | linux-firmware's `ath10k/WCN3990/hw1.0/`, through the vault | `ath10k/WCN3990/hw1.0/` |

The image carries no linux-firmware, so the tail holds every file the
kernel asks for. Without the GPU's microcode and zap shader the GPU does not
start and Denial has no screen. ath10k asks for `hw1.0/barbet/<file>` first
and falls back to `hw1.0/<file>` (`ath10k_fetch_fw_file()`), so the board
data sits under `barbet/` and `firmware-5.bin` beside it.

The modem's `image/` folder is 99,411,980 bytes; the vendor set the tail
carries is about 39.8 MiB in 187 files (7.9 MiB, 126 of them, the carrier
configurations). The modules and the tail
units are added to that. The `boot_b` partition is 96 MiB (100,663,296
bytes); `android-v2` refuses an image that does not fit.

The tail turns on dmail, whose `modem-setup` starts `rmtfs` and
`tqftpserv` and then the modem, which boots the WLAN firmware: without it
there is no `wlan0`. `dmail/device.toml` names the IPA v4.7's data
endpoints: DPM's `rx` is the pipe the modem receives on, the AP's
AP_MODEM_TX (2), and `tx` the AP's AP_MODEM_RX (16).

The ADSP stays offline at boot because the kernel's `qcom,sm7250-adsp-pas`
resource sets `.auto_boot = false` (`drivers/remoteproc/qcom_q6v5_pas.c`),
and it must start only after the modem has booted the WLAN firmware. dmail's
`modem-setup` keeps that order
([issue #10](https://github.com/denialwm/phonewave/issues/10)): it stops this
ADSP before it starts the modem, then starts the ADSP once the WLAN firmware
service is up, so the sensors and the sound card come up after Wi-Fi, at boot
and after every modem restart.

The compute DSP (CDSP) also stays off at boot; the tail's `phone.conf`
names it in `remoteproc-start=`, so `remoteproc-start.service` starts it
once udev has bound it. It has no ordering with the modem. TrustZone
authenticates it only while its compute NoC path to memory is voted, which
the kernel does from linux-perpetua #254 on; an older kernel fails with
"failed to authenticate image and release reset" and the unit reports it.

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
Digital Volume Control                 104
Stereo1 DMIC Mux                       DMIC1
Sto1 ADC MIXL DMIC Switch              on
ADC1 Capture Volume                    63
```

It is a UCM profile, `services/audio/ucm/ucm2/Qualcomm/sm7250/barbet`,
selected by the card's `sm7250` driver and `barbet` name. WirePlumber applies
it; the ALSA restore units must not write a different saved route over it,
so every image keeps only `alsa-restore.service`'s store at shutdown
(`image/rootfs`).

The `barbet` card appears once `modem-setup` has started the ADSP.
Microphone capture also carried a DC offset in the bring-up.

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

The boot-time setup, before the root file system, finds no patch and leaves
the controller on its ROM; bluetoothd's power-on sets it up again with the
patch and the factory address. That setup does not wait for the modem: the
controller keeps running while the modem boots the WLAN firmware.

The controller follows the QCA in-band-sleep handshake but does not wake from
deep sleep, so the device tree sets `qcom,no-deep-sleep`
(denialwm/linux-perpetua#110). With deep sleep on, it stops answering
after two seconds of idle and the next command crashes it.

## Clock

The PM8150's RTC keeps counting while the phone is off, but from a base of
its own (it read 1971 in December 2026), and the device tree grants no
`allow-set-time`, so Linux cannot set it. The tail turns on rtc-offset
(services/clock/rtc-offset), which keeps the difference in
`/var/lib/rtc-offset` and puts the clock right at boot, before NTP answers.

## USB power

The DWC3 controller, its Qualcomm glue and the HS PHY forbid runtime PM, so
with no cable attached they stayed powered, and the PHY kept the RPMh XO clock
on through suspend. The tail's `phone.conf` names all three in
`runtime-pm-auto=`. It needs the kernel's Type-C port (linux-perpetua #201),
which tells the controller the cable is gone, and the glue's resume fix
(#203), without which USB does not come back after a suspend.

## Fingerprint

The rear reader is an FPC1020-family sensor whose SPI bus TrustZone owns.
Linux never touches the bus: the kernel driver (linux-perpetua's
`fpc-qsee`) resets the module (GPIO 16), waits for its interrupt
(GPIO 112), loads the phone's own `fpctzappfingerprint.mbn` through
QSEECOM, and relays command frames between one worker and the trusted
application. The worker behind fprintd (`fingerprint-phonewave`'s
`fpc-qsee-worker`) serves the application's file-service callbacks on the
kernel's second node and drives the biometric API. It answers both host
services the application uses: the plain file service (listener `0xa`) and
the GlobalPlatform secure-file service (`0x7000`, 504 KiB) through which
the template database is stored and loaded.

The worker finds the finger itself (`Contact=sensor`): it arms the sensor
and waits for its interrupt. Armed, the sensor also pulses the line with
nothing on it, so the kernel counts only an edge that is still high when it
looks, and the worker confirms each with a trial capture, which answers 1
when no finger is there. The application's qualify command answers 0 even
to a real finger, so it is not used. A verification whose first image does
not match takes a second one 100 ms later, while the finger stays: the
first is often of a finger still landing.

The boot image tail carries what the stock system used for the sensor:
the signed `fpctzappfingerprint` split image, `fingerprint/sensor.conf`
naming `fpc-qsee` for the helper, and Denial's `denial/fingerprint.json`.
The fprintd drop-in allows the worker's device nodes.

The application files templates under an active fingerprint set that lives
only in its memory (biometric command 9 selects it; 8 is the delete), and
list, identify and delete see only that set. A reloaded application starts
on 0xffffffff, so the worker selects set 0 after every database load, as
the stock HAL does for Android user 0. The GPFS listener also depends on
the kernel placing its buffer at the start of its 1 MiB pool; elsewhere
every store and load fails inside the application with -6.

The application commits a template only with an authentication token from
the phone's Gatekeeper, which runs inside the keymaster64 application the
bootloader loads. It is reached through `/dev/qseecom_app`, as on vili,
and `phone.conf` turns on:

- `secure-storage=qseecom-rpmb` turns on
  `qseecom-secure-storage-rpmb.service`, which runs
  `qseecom-secure-storage --rpmb-only`: keymaster64 keeps its store in RPMB
  (listener `0x2000`), and the GPFS listener stays with the fingerprint
  driver. Nothing writes persist, so the tail mounts it read-only
  (`run-persist.mount.d`). Key programming is refused, so the RPMB key stock
  Android on slot A set is never touched.
- `gatekeeper=qseecom-offsets` turns on `qseecom-gatekeeper-offsets.socket`,
  the PIN provider at `/run/gatekeeper/worker.sock`. This keymaster64 takes
  the older offset/length Gatekeeper commands (0x1001/0x1002) rather than
  vili's CBOR ones, so its unit starts the worker with `--layout offsets`.

Adding a finger follows every other phone with a hardware provider:
Denial's settings ask for the PIN, and deniald's one-enrollment broker on
`/run/fingerprint-enroll/enroll.sock` checks it with the PIN provider and
answers the worker's `NXEA1` request with the token for the application's
challenge. Before handing the token over, the worker installs
keymaster64's token key into the application (session command 5). This
keymaster64 hands the key out only after the version handshake its HAL
runs first (0x200, then 0x207). Without a token the worker does not enroll.

To test: boot with the tail and the `fingerprint-phonewave` package, then
`fprintd-list <user>` (discovery), enroll a finger from Denial's settings
(`dmesg | grep fpc` shows the application start),
reboot, and unlock with it.

## Notes

- The battery gauge is voltage-derived: the percentage is an estimate, not a
  coulomb count.
- The kernel suspends (s2idle) and wakes on the RTC. Nothing suspends the
  phone on its own yet; the idle policy belongs to Denial.
- Microphone capture is mono, 32 kHz. The DC offset of the bring-up went with
  the PRI TDM data delay (linux-perpetua, `qcom,tdm-data-delay = <2>`). At
  0 dB the mics were quiet (noise floor -88 dBFS), so the UCM sets ADC1 to
  +24 dB (phonewave#73).
