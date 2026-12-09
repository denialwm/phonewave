# Motorola Moto G42 (hawao)

Qualcomm SM6225 (khaje), Adreno 610, 4 or 6 GB RAM, UFS. The phone runs
Denial on linux-perpetua from slot A, from the image every phone shares
(`image/`), on `userdata`. boot_a holds the kernel and after it the tail:
modules, the firmware the tail carries and boot/tail/. vendor_boot_a holds
the early userspace as its ramdisk, beside the device tree the bootloader
picks.

The kernel replaces the bootloader's device tree with its own (FDT
handoff); the bootloader picks the vendor_boot tree, whose root must read
"qcom,khaje", and hands over the Bluetooth and Wi-Fi addresses in its boot
arguments. Android boot header v3, as on the phones launched with Android
12: the ramdisk is vendor_boot's, and boot carries only the kernel, so the
tail is in the page after it, where the early userspace of every release
looks for it (before phonewave 3e7be4d it did not read a ramdisk size from
the header). `boot/build-boot.sh` builds the kernel from a local
linux-perpetua tree (`devices/hawao`) and packs it with the tail on the
boot_a header with linux-perpetua's `devices/boot/android-gki --tail`,
uncompressed, as the phone booted it, with the AVB footer. It takes the
ramdisk of an init_boot image of `image/init-boot` (the one a release ships
beside its userdata.img) and writes vendor_boot with mkbootimg: the header,
command line and device tree of the vendor_boot_a read back from the phone,
less the postmarketOS parameters, and this ramdisk in place of its own.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/hawao`:
stock/ the 96 MiB boot_a read back from the phone with an unsigned AVB
footer, the template of the header and footer, and vendor_boot_a as read
back (no footer), the template of its header and the source of its device
tree; firmware/tail/ the firmware
the tail carries, laid out as its firmware/: the WCN3950 patch and NVMs
(bt_firmware), the AW88261 parameters and SQE microcode (vendor firmware),
and the ath10k board data (modem image/); boot/ the built images.

The ADSP, CDSP, modem, GPU zap, IPA and WLAN firmware stay in the booted
slot's `modem` partition (ext4, `image/`, Android's /vendor/firmware_mnt):
`boot/tail/stock-firmware.conf` binds its folder over
firmware/qcom/sm6225/motorola/hawao, where the device tree asks for the
split `.mdt` files. Squashed, they would not fit beside the kernel in the
96 MiB partition.

Building: `boot/build-boot.sh INIT_BOOT [--name NAME]` writes the vault's
boot/boot-NAME.img and boot/vendor_boot-NAME.img. `PHONEWAVE_KERNEL` names the linux-perpetua tree
(default: `linux-perpetua` beside this repository) and `PERPETUA_OUT` its
build folder (default: `build-hawao` beside the tree). Needs avbtool,
mkbootimg, unpack_bootimg and mkfs.erofs (erofs-utils). A new init_boot needs a new
boot image.

## Partitions

- Never switch the active slot (a), and never write vbmeta, dtbo,
  bootloader, firmware, modem, persist, EFS or calibration partitions.
- `boot_a` and `vendor_boot_a` are the only boot-chain partitions the
  images go to. The rollback of vendor_boot_a is the vault's
  stock/vendor_boot.img.
- `userdata` holds the root. Do not boot Android: it would format it.

## Installing

From the bootloader (Volume Down + Power from power-off; `reboot
bootloader` boots normally on this phone, which has no reboot-mode node):

```sh
fastboot flash vendor_boot_a vendor_boot-NAME.img
fastboot flash boot_a boot-NAME.img
fastboot reboot
```

`fastboot boot boot-NAME.img` starts a kernel without writing it, but the
early userspace then finds no modules: it mounts them from the boot
partition that holds the running kernel's.
