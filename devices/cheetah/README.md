# Google Pixel 7 Pro (cheetah)

Google Tensor gs201, Mali-G710 MC10, 12 GiB RAM, UFS. The phone runs Arch
Linux on linux-perpetua from slot B, using the shared Phonewave root image
(`image/`) on `userdata`. `boot_b` holds the legacy LZ4 kernel (`Image.lz4`)
with the EROFS modules/firmware/configuration tail appended after it;
`vendor_kernel_boot_b` holds the Phonewave initramfs and the vendor device
tree whose identity (`"google,GS201 Cheetah"` / `"Cheetah"`) ABL fixes up
and `ARM64_FDT_HANDOFF` replaces with the built-in `gs201-cheetah.dtb`.

The initial port enables the 60/120 Hz S6E3HC4 display with ambient mode and
`/dev/fp_illumination`, Mali-G710 (Panthor), Synaptics S3908 touch, Wi-Fi and
Bluetooth (BCM4389), AoC audio (`google,gs101-sound`, CS35L41 protection DSP,
PDM mics), AoC USF sensors via `steinerd`, CS40L26A haptics, max77759/max17042
charging and bypass charging, and Trusty (`g7.app` Goodix G7 optical UDFPS +
Gatekeeper + Keymaster). Untested subsystems (modem, GNSS, NFC, and cameras) are
omitted from this initial bring-up.

## Sensors

The sensors hang off the always-on compute (AoC), which runs Google's USF
framework. The tail's `aoc.service` (`libexec/cheetah-aoc`) starts
`181d0000.remoteproc`, and `steinerd` (`services/sensors/steinerd`) loads
`steinerd/usf/registry` (`cheetah_dvt.reg`, `append/motion_state.reg`, and
factory calibration files from `/run/trusty/persist/sensors/registry/`).
`steinerd.service.d/usf.conf` grants access only to `char-rpmsg_char` while
keeping `steinerd.service`'s upstream `PrivateDevices=yes` intact.

## Audio

Audio uses upstream `google,gs101-sound` (`model = "Pixel 7 Pro"`), matching
`Pixel-7-Pro/HiFi.conf` and `conf.d/gs101/Pixel 7 Pro.conf`. On card probe,
`cheetah-speakers.service` (`libexec/cheetah-speakers`) loads Cirrus speaker
protection firmware (`cs35l41-dsp1-spk-prot-cheetah{.wmfw,.bin,-r.bin}`) with
factory calibration from `/run/trusty/persist/audio/speaker.cal`, validates readback,
creates `/run/cheetah-speakers/ready` so UCM exposes `Speaker`/`Earpiece`, and
restarts WirePlumber. `alsa-restore.service.d/50-udev-restores.conf` disables
the second ALSA restore so UCM/DSP routes are not overwritten.

## Partitions

Slot A is kept untouched as the stock fallback; only slot B boot-chain
partitions and `userdata` are written for Phonewave:

- Never write an `_a` partition, never switch the active slot, and never touch
  `vbmeta`, `dtbo`, `vendor_boot`, `bootloader`, `firmware`, `modem`, `persist`,
  or `mfg_data`.
- `boot_b` (PARTUUID `66faaa22-fa48-4436-9dc2-d23102f20ead`): Android v4 boot
  image holding legacy LZ4 `Image` + EROFS tail (`modules`, firmware,
  `steinerd/`, `denial/`, `fingerprint/`, `systemd/`).
- `vendor_kernel_boot_b` (PARTUUID `631eda59-65a1-45d7-9f34-a29b18e14131`):
  Android v4 vendor boot image carrying the Phonewave initramfs and stock
  vendor identity DTB.
- `userdata` (PARTUUID `673bd441-79c3-43fd-9d92-5d5cf6322886`): shared Arch
  Linux ARM ext4 rootfs.

## Vault inputs

Private vendor binaries stay outside the repository under
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/cheetah`:

- `stock/boot.img` and `stock/vendor_kernel_boot.dtb` (carrying stock identity
  `"google,GS201 Cheetah"` and `"Cheetah"`).
- `firmware/tail/aoc.bin`
- `firmware/tail/brcm/brcmfmac4389c1-pcie.google,gs201-cheetah.{bin,txt,clm_blob}`
- `firmware/tail/brcm/BCM.google,gs201-cheetah.hcd`
- `firmware/tail/cirrus/cs35l41-dsp1-spk-prot-cheetah{.wmfw,.bin,-r.bin}`
- `firmware/tail/cs40l26{.wmfw,.bin,-calib.wmfw,-dvl.bin,-svc.bin}`
- `firmware/tail/trusty/g7.app`
- `sensors/cheetah_dvt.reg` and `sensors/append/motion_state.reg`

## Packaging and flashing

`image/pack trusty-storage trusty-keymaster` builds the Trusty packages named
in `boot/tail/tail-packages` before running `boot/build-boot.sh`. Flash only
slot B images from the bootloader (`Power + Volume Down`) or over SSH onto the
explicit slot B block devices:

```sh
fastboot flash boot_b boot-cheetah.img
fastboot flash vendor_kernel_boot_b vendor_kernel_boot-cheetah.img
fastboot reboot
```

## Recovery

Hold a volume key during early boot, or create `/etc/phone-rescue` on `userdata`,
to drop into the early userspace rescue shell and fastboot gadget over USB.
To return to stock Android, flash the factory `boot.img` and
`vendor_kernel_boot.img` back to slot B (`boot_b` and `vendor_kernel_boot_b`).
