# Xiaomi Redmi Note 11 Pro+ 5G (pissarro)

MediaTek Dimensity 920 (MT6877V/TZA), Mali-G68 MC4, 8 GB RAM, 256 GB UFS, 2S
dual-cell battery, 1080x2400 60/120 Hz DSC video-mode AMOLED panel. The phone
runs Arch Linux on linux-perpetua from the shared image (`image/`) on
`userdata`. `pissarro` is A/B with active slot `_b` and has no `init_boot`
partition, so `boot_b` (128 MiB) holds the gzip-compressed kernel, the shared
early userspace ramdisk, the stock DTB table, and after them the erofs tail
(modules, unit links, and hardware configuration).

## Boot image

The kernel replaces the bootloader's device tree with its own (FDT handoff).
Android boot header v2 (128 MiB `boot_b` partition, 2048-byte pages, stock DTB
table preserved for LK). `boot/build-boot.sh` takes the ramdisk of the
`init_boot` image `image/build` wrote and packs it with linux-perpetua's
`devices/boot/android-v2` (without `--dtb`) and `--tail`.

Vendor firmware is not packed into `boot.img`: `boot/tail/libexec/stock-firmware`
reads all Android LP extents of `super` (slot 1 for `_b`) in early userspace,
maps multi-extent `vendor_b` read-only via `dmsetup`, mounts it read-only
(`ext4,ro,noload`) at `/run/stock-firmware/vendor` (exposing Beanpod TEE TAs
under `thh/ta/`), copies the phone's own per-unit Wi-Fi calibration from
`nvdata`, and overlays/binds the firmware read-only onto
`/usr/lib/modules/<release>/firmware/{mediatek,cirrus}`.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/pissarro`:
`stock-backup/boot_b.img` (the stock `V816.0.15.0.TKTEUXM` boot image, template
of the v2 header and stock DTB table) and `boot/` (the built images).

Packaging a kernel release N: run
`boot/build-boot.sh N INIT_BOOT [--name NAME]`. It builds `devices-N-pissarro`
through linux-perpetua-build unless it exists and writes
`boot/boot-NAME.img` in the vault. (MD1 modem, `mtk-ccci-fsd`, and `dmail`
remain disabled until NVRAM/DRDI is resolved.)

## Partitions

`pissarro` is A/B (`slot-count: 2`) and stays on slot `_b`.

- Never flash any `_a` partition (`boot_a`, `dtbo_a`, `lk_a`, `vbmeta*_a`, etc.)
  and never switch the active slot.
- Never write `lk*`, `preloader*`, `dtbo*`, `vbmeta*`, `super`, `md1img*`,
  `persist`, `nvram`, `nvdata`, `nvcfg`, `protect1`, `protect2`, `proinfo`,
  or `seccfg`.
- `boot_b` (128 MiB) is the only boot-chain partition a kernel writes. Its
  rollback is the stock `V816.0.15.0.TKTEUXM` `boot_b.img`.
- `boot_b` is UFS power-on write-protected in Linux (`DATA PROTECT`), so it
  must be flashed from LK fastboot, never from rescue fastboot or `dd` in Linux.
- `userdata` holds the Denial root filesystem once installed. Writing it
  replaces Android's user data.

## Installing

Enter LK fastboot with **Power + Volume Down** from power-off, or directly from
a running Linux session with `sudo systemctl reboot --reboot-argument=bootloader`
(or `sudo reboot bootloader`, which sets `MT6359_RTC_PDN1` bit 13 and
`WDT_NONRST_REG2` bit 2 via kernel reboot notifiers). From LK fastboot:

```sh
fastboot flash boot_b boot-NAME.img
fastboot reboot
```

With no Denial root on `userdata` the phone stops at the install screen,
whose fastboot writes the root and optional SSH key:

```sh
fastboot flash userdata userdata.img
fastboot flash ssh-key ~/.ssh/id_ed25519.pub
fastboot reboot
```

## Recovery

Hold a volume key while the phone starts to stop at the install screen
(fastboot + USB SSH). To return to stock Android, flash the stock
`V816.0.15.0.TKTEUXM` `boot_b.img` to `boot_b` from LK fastboot.

## Denial

`mediatek-dpu` drives the panel and has no render node; `panfrost` renders.
The tail's `denial.service.d/pissarro.conf` points Denial at `/dev/dri/renderD128`.
