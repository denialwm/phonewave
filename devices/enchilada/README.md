# OnePlus 6 (enchilada)

Qualcomm SDM845 (Snapdragon 845), 6.28-inch 1080x2280 Samsung SOFEF00 at
60 Hz, Synaptics RMI4 S3706B touchscreen, 6 or 8 GB RAM, 64 or 128 GB
UFS. The WCN3990 Wi-Fi and Bluetooth sit behind the modem, the WCD9340
carries the microphones and the headphone/earpiece path, and the front
IMX371 and the rear IMX519/IMX376 cameras connect through CAMSS.

The phone runs Denial on linux-perpetua from slot B. `boot_b` holds the
android-legacy boot image: the gzip kernel, the ramdisk and the device
tree, with the kernel replacing the bootloader's device tree. Slot A keeps
stock Android and is never written. The root filesystem is on `sda17`;
`sda18` is spare.

The bootloader boots the active slot. While stock Android on slot A is
active, installing Denial needs a one-time `fastboot --set-active=b`
(either before or after flashing `boot_b`); this only changes the active
slot, it does not write slot A. After that slot B stays active, and
`slot-success` marks it successful once Denial and SSH have been up for a
minute.

## Partitions

- Never write slot A (stock Android) and never write vbmeta, dtbo,
  bootloader, firmware, modem, persist, EFS or calibration partitions.
- `boot_b` is the only boot-chain partition the boot images go to.
- `sda17` holds the root filesystem; `sda18` is spare.

## Installing

From fastboot (Volume Up + Power; the running phone can reboot to fastboot
with Volume Down held, do not use `reboot bootloader`, which enters EDL on
this phone):

```sh
fastboot flash boot_b boot-NAME.img
fastboot --set-active=b     # only when the bootloader is still on slot A
fastboot reboot
```

With the bootloader already on slot B, only `fastboot flash boot_b` and a
reboot are needed.

The boot image is an android-legacy image built with linux-perpetua's
`devices/boot/android-legacy` from the stock `boot_b` template and this
device's initramfs. The shared image has not been booted on this phone yet:
its boot tail needs an android-legacy writer (`devices/boot/android-legacy`
has no `--tail`), so there is no `boot/` here yet.

## Audio

Playback is the max98927 speaker pair on QUAT MI2S RX (MultiMedia1) and the
headphone/earpiece path through SLIMBUS_0_RX (also MultiMedia1) in the
device's UCM `HiFi` verb. Capture is the WCD9340 SLIMBUS_0_TX front end on
`hw:0,2`, two channels: channel 0 is the top microphone
(ADC3/DEC6/TX6) and channel 1 the bottom one (AMIC4/ADC4/DEC0/TX0). The
TX6 -> TX0 order matters, since the AFE takes the SLIM TX list in the
order it was built and the reverse order records exact digital silence.

The WCD9340 MCLK and RX_BIAS regulators are kept on during capture by the
`AIF*_CAP` -> `MCLK`/`RX_BIAS` routes in the kernel's WCD9340 DAPM map;
without them a capture-only stream runs with no ADC clock and data stays
zero. Those routes are a local kernel patch, not yet in linux-perpetua.

The UCM profile is in `services/audio/ucm`
(`ucm2/conf.d/sdm845/OnePlus 6.conf` -> `ucm2/Qualcomm/sdm845/enchilada/HiFi.conf`).

## Cameras

The three sensors are described in `sdm845-oneplus-enchilada.dts` (CAMSS,
CSID, CSIPHY, fixed camera regulators and pinctrl): front IMX371 on
CSIPHY2, rear primary IMX519 on CSIPHY0 with LC898217XC autofocus, rear
secondary IMX376 on CSIPHY1 with LC898217XC autofocus. The camera stack is
merged in linux-perpetua (PR #215); preview and capture are served by braun.

## Notes

- The PM8998 RTC counts from 1970-08-05 and cannot be set; `rtc-offset`
  keeps the clock across reboots and NTP corrects it.
- NFC is the NXP PN553; GNSS comes from the modem through dmail/geoclue.
- Vibration is the PMI8998 LRA haptics driver from sdm845-mainline, whose
  input device is `pmi8998_haptics`; it is proposed for linux-perpetua in
  PR #282.
