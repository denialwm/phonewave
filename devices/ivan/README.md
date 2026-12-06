# OnePlus Nord CE 2 5G (ivan)

MediaTek Dimensity 900 (MT6877), Mali-G68 MC4, 8 GB RAM, 128 GB UFS, 2S
dual-cell battery. The phone runs Arch Linux on linux-perpetua from the
shared image (`image/`) on `userdata`. `ivan` is non-A/B and has no
`init_boot` partition, so `boot` holds the gzip-compressed kernel, the shared
early userspace ramdisk, the stock DTB table, and after them the erofs tail
(modules, unit links, hardware configuration, and `mtk-ccci-fsd`).

Display (60/90 Hz OLED + AOD), Panfrost/PanVK GPU, FocalTech touch + DT2W,
haptics, Goodix G3s under-display fingerprint (Trustonic Kinibi 500a TEE +
Gatekeeper hardware PIN), Wi-Fi 6 (MT6635/mt7921-soc), Bluetooth (BTIF),
audio (TFA9873 speaker + MT6359 codec/mics/3.5 mm jack), all 4 cameras
(64 MP OV64B, 8 MP IMX355, 2 MP GC02M1, 16 MP IMX471 on MT6877 ISP 6s +
braun Vulkan preview), 5G/4G modem (MD1 CCCI/DPMAIF + dmail + mtk-ccci-fsd),
AP IIO sensors (ICM42607P, AK8975/MMC, TCS3701), microSD, NFC, LVTS thermals,
and 18 W USB-C PD + 2S MP2650 charging work. Hardware video decode, GNSS,
and USB host mode are not there yet.

## Boot image

The kernel replaces the bootloader's device tree with its own (FDT handoff).
Android boot header v2 (32 MiB `boot` partition, 2048-byte pages, stock DTB
table preserved for LK, unsigned AVB hash footer). `boot/build-boot.sh` takes
the ramdisk of the `init_boot` image `image/build` wrote and packs it with
linux-perpetua's `devices/boot/android-v2` (without `--dtb`) and `--tail`.

Vendor firmware is not packed into `boot.img`: `boot/tail/libexec/stock-firmware`
reads the Android LP metadata of `super` in early userspace, mounts stock
`vendor` and `odm` read-only with `erofs,fsoffset=`, copies the phone's own
per-unit Wi-Fi calibration from `nvdata`, and overlays them read-only onto
`/usr/lib/modules/<release>/firmware/{mediatek,trustonic}`.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/ivan`:
`backups/boot.img` (the stock `IV2201_11_A.13` boot image, template of the v2
header, stock DTB table, and AVB parameters) and `boot/` (the built images).

Packaging a kernel release N: run `image/pack mtk-ccci-fsd`, then
`boot/build-boot.sh N INIT_BOOT [--name NAME]`. It builds `devices-N-ivan`
through linux-perpetua-build unless it exists and writes
`boot/boot-NAME.img` in the vault.

## Partitions

`ivan` is non-A/B (`slot-count: 0`, single `boot`, `userdata`, `super`).

- Never write `lk`, `preloader`, `dtbo`, `vbmeta*`, `super`, `md1img`,
  `persist`, `nvram`, `nvdata`, `nvcfg`, `protect1`, `protect2`, `proinfo`,
  or `oplusreserve*`.
- `boot` (32 MiB) is the only boot-chain partition a kernel writes. Its
  rollback is the stock `IV2201_11_A.13` `boot.img`.
- `userdata` holds the Denial root filesystem. Writing it replaces Android's
  user data.
- `fastboot boot` crashes LK (`lk_crash`) on `oplus6877`; always use
  `fastboot flash boot`.

## Installing

Enter the bootloader with **Power + Volume Down** from power-off. From the
bootloader:

```sh
fastboot flash boot boot-NAME.img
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
(fastboot + USB serial shell). To return to stock Android, flash the stock
`IV2201_11_A.13` `boot.img` to `boot` and factory reset from Android recovery.

## Denial

`mediatek-dpu` drives the panel and has no render node; `panfrost` renders.
The tail's `denial.service.d/ivan.conf` points Denial at `/dev/dri/renderD128`.
