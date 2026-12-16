# Google Pixel 6 (oriole)

Google Tensor gs101, Mali-G78 MP20, 8 GB RAM, UFS. The phone runs Arch
Linux on linux-perpetua from slot B, from the image every phone shares
(`image/`), on `userdata`. boot_b holds the kernel, the early userspace as
its ramdisk, and after them the tail: modules, the Wi-Fi firmware and
boot/tail/. Charging, the display, the touchscreen, the GPU, Wi-Fi, the
speakers and the microphones work; Bluetooth, the modem, the cameras and
suspend are not there yet.
`ssh 10.77.71.2` reaches the phone over USB.

The kernel replaces the bootloader's device tree with its own (FDT
handoff). Android boot header v4, and no init_boot partition: the
bootloader loads the vendor_boot ramdisk and then boot's, so boot carries
the shared early userspace. `boot/build-boot.sh` takes the ramdisk of the
init_boot image `image/build` wrote (`image/init-boot`) and packs it on the
stock boot image's header with linux-perpetua's `devices/boot/android-gki
--lz4 --ramdisk --tail`: the kernel as legacy LZ4, as the stock image
carries it, the ramdisk, the tail in the page after it, where the early
userspace looks for it, and the AVB footer.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/oriole`:
stock/ the factory boot image of the tested release (CP1A.260405.005), the
template of the header and footer; firmware/tail/ the Wi-Fi firmware, laid
out as the tail's firmware/ (the stock vendor image's fw_bcmdhd.bin,
bcmdhd_clm.blob and bcmdhd.cal under brcmfmac's names, under trusty/ its
g6.app, the fingerprint sensor's signed trusted app, and at the top its
cs40l25a_clab.wmfw, cs40l25a_clab.bin and cs40l20.bin, the CS40L25A
haptics DSP's firmware, tuning and wavetable, and aoc.bin, the always-on
compute's firmware, under google/gs101-aoc/ the stock vendor image's
etc/aoc/HANDSET.dat and HANDSFREE.dat, its call tunings, and under
brcm/bcm4776/ the GNSS receiver's, GNSS below); sensors/ the stock vendor
image's sensor registry scripts (oriole_dvt.reg,
append/motion_state.reg); boot/ the built images.
aoc.bin alone is 14.5 MiB; `image/boot-tail` compresses the tail with LZ4,
which it needs to fit in boot_b.

## Sensors

The sensors hang off the always-on compute (AoC), which runs Google's USF
sensor framework. The tail's `phone.conf` names it in
`remoteproc-start=`, and phonewave-system starts it once its remoteproc
driver is up; steinerd (`services/sensors/steinerd`) then loads
the sensor registry into it, `steinerd/usf/registry`: the stock vendor
scripts from the tail and the phone's factory calibration from persist,
and offers the accelerometer, gyroscope, compass, light, proximity,
barometer, step counter, and the pickup, double-twist and significant-motion
events on D-Bus.

Packaging a kernel release N: `boot/build-boot.sh N INIT_BOOT [--name
NAME]` builds it through linux-perpetua-build unless the release exists,
and writes the vault's boot/boot-NAME.img. A new init_boot needs a new boot
image.

## Audio

The always-on compute also owns the audio: it mixes what the phone plays
into the two CS35L41 amplifiers on its TDM_0 (the top one drives the
earpiece and plays the left channel, the bottom one the loudspeaker and the
right) and records the three PDM microphones. The kernel's card is
"Pixel 6" (id P6); the shared UCM profile
(`services/audio/ucm/ucm2/Google/gs101/Pixel-6/`) offers its HiFi speakers
and microphones, and the earpiece alone, as stock's handset path does it:
the top amplifier past its DSP at stock's handset gain, the loudspeaker
muted. PipeWire shows the earpiece as a second profile, since it and the
speakers share the stream. Both need the kernel's AoC series, not merged
yet.

The amplifiers run stock's speaker protection on their DSPs: the tail's
firmware/cirrus/ holds the stock vendor image's protection firmware and its
top and bottom tunings, under the names upstream cs35l41 asks for (the
vault's firmware/tail/cirrus/). Upstream cs35l41 would otherwise play past
the DSP at 0 dB, so cs35l41-protection (services/audio/cs35l41-protection)
sets them up as the sound card comes, from the tail's
`cs35l41-protection.conf`: it mutes both, loads the
protection firmware, hands each amplifier its factory calibration from
persist's `audio/speaker.cal` and turns them up to stock's levels only when
both read it back. Only then does it create `/run/oriole-speakers/ready`,
which the UCM profile needs before it offers the speakers, and restart a
WirePlumber or callaudio that read the profile before. A failure leaves the speakers
muted and unoffered, and says why in the unit's log.

The microphones record as stock records them: through the AoC's spatial
module (a stereo stream), past a DC blocker, at stock's 22 dB record gain;
the kernel sets these. The boost converters' peak current is stock's for
music, 1.7 A on the top amplifier and 1.9 A on the bottom one.

## Partitions

Stock Android CP1A.260405.005 is on slot B, the active one; slot A is
untouched.

- Never write an `_a` partition, never switch the active slot, and never
  write vbmeta, dtbo, vendor_boot, bootloader, firmware, modem, persist or
  calibration partitions.
- `boot_b` (PARTUUID `93f8d242-1761-4911-83f1-cdefb87ef4e9`) is the only
  boot-chain partition a kernel may go to, stated before the write and read
  back afterwards. Its rollback is the stock `boot.img` of the factory
  image.
- `userdata` (PARTUUID `a73b8825-c087-4c16-b100-552da42e9027`) holds the
  root. Stock Android cannot use it any more: it asks for a factory reset,
  which would erase the install. Do not confirm it.

## Installing

`image/build` builds the shared image and its init_boot; `boot/build-boot.sh`
packs that init_boot into boot-NAME.img. From the bootloader (Power + Volume
Down, held from power-off until its menu appears):

```sh
fastboot flash boot_b boot-NAME.img
fastboot reboot
```

With no image on `userdata` the phone stops in the rescue, whose fastboot
takes the root, and then the SSH key, which it keeps in the root it finds
installed, so after the root:

```sh
fastboot flash userdata userdata.img
fastboot flash ssh-key ~/.ssh/id_ed25519.pub
fastboot reboot
```

The phone starts in setup; the flashed key becomes the account's SSH key.
`fastboot boot boot-NAME.img` starts a kernel without writing it, but the
early userspace then finds no modules: it mounts them from the boot
partition that holds the running kernel's.

## Fastboot and recovery

The early userspace stops in its rescue (its own fastboot, a shell on the
USB serial port) when a volume key is held while it starts, when the root
holds `/etc/phone-rescue`, or when no root is found. Leave the rescue with
`sync; reboot -f`.

Back to stock Android: flash the factory image's `boot.img` to `boot_b`, and
its `userdata` handling as Google's flashing instructions say (a factory
reset from Android's recovery does the same).

## Wi-Fi

A BCM4389 on PCIe, on brcmfmac. The address is the bootloader's, handed off
from its `/chosen/config`. WPA2 and WPA3-Personal work on 2.4 and 5 GHz;
the firmware leaves SAE to wpa_supplicant.

## USB

dwc3 keeps the USB controller powered until userspace allows runtime PM.
The tail's `phone.conf` names it in `runtime-pm-auto=`, and
phonewave-system allows it at boot, so the controller suspends
5 s after the cable is gone.

## Trusty

The bootloader starts Trusty, the secure OS, beside Linux; linux-perpetua's
Trusty driver reaches it, and `trusty-storage` serves its storage
(`services/trusty/trusty-storage`), which mounts `persist` at
`/run/persist` (the image's `run-persist.mount`), where Trusty's storage
that outlives a reset lives, and `trusty-apploader` then loads the tail's `firmware/trusty/`
apps. `trusty-keymaster` then configures Keymaster with the stock build's
versions (the tail's `trusty-keymaster.conf`: only ever
raise them) and agrees the shared HMAC key that auth tokens are signed
with. Android kept the rest of Trusty's storage on `userdata`, so the
install reset it, as a factory reset would. Device names under `/dev/sd*`
change between boots: name partitions by label or PARTUUID only.

The `trusty-storage` and `trusty-keymaster` packages are not in the image
every phone shares: the tail's `tail-packages` names them, `image/boot-tail`
puts the files `image/pack` built in the tail, and phonewave-system installs
them at the first boot that lacks them (`image/README.md`). Run `image/pack
trusty-storage trusty-keymaster` before `boot/build-boot.sh`.

## Modem

A Samsung Shannon 5123 on PCIe, with its control on SPI: linux-perpetua's
shannon driver boots it when `modem-setup` asks (a devlink reload), and
dmail drives it over SIT (`dmail/device.toml`). Nothing private ships: the
kernel loads the CP's files through the tail's `firmware/google/gs101-modem/`
links into the phone's own partitions, which the early userspace mounts
read-only under `/run/stock-firmware` (`boot/tail/stock-firmware.conf`,
`image/stock-firmware`). dmail's `modem-setup` waits for the modem's
control on SPI and mounts persist before it boots the CP:

| File | From |
| --- | --- |
| `modem.bin` | the booted slot's `modem` partition, `images/default/`, beside the carrier configurations dmail reads |
| `nv_normal.bin`, `nv_protected.bin` | `efs` |
| `replay_region.bin` | `modem_userdata` |
| `cpsha` | `persist/modem/`, through `/run/persist` (without it the CP boots with a zero cpsha) |

The CP always boots with the stock NV. While it runs, it saves its NV and
its efs files over its RFS port: `rfsd` (services/modem/rfsd) serves them
from `/var/lib/rfsd`, and reads its carrier configurations from the modem
partition. udev starts `rfsd@wwan0rfs0` when the port appears; the tail's
`rfsd.conf` says where the partitions are. Android keeps
the partitions as it left them.

## GNSS

A Broadcom BCM47765 on SPI, beside the modem: linux-perpetua's
`gnss-bcm47765` driver gives it as `/dev/gnss0`, of type `BRCM`, and powers
it while the device is open. dmail drives it and publishes its fixes on
`Location1` and its NMEA socket (dmail's DESIGN.md, Broadcom receiver).
It needs two Broadcom files, which the vault's `firmware/tail/brcm/bcm4776/`
holds and the tail carries: `SensorHub.patch`, the stock vendor image's
`firmware/SensorHub.patch` as is, and `gll-patch-4776_A0.bin`, the ESW
patch cut out of its `bin/hw/gpsd` (pixel6-mainline-nura's
`bcm4776-fwcut VENDOR_DIR OUTDIR` cuts it). Every start is a cold start.

## Denial

exynosdrm drives the panel and has no render node; panfrost renders.
Denial's launcher finds panfrost's render node itself.
