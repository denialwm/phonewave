# Motorola Moto G42 (hawao)

Qualcomm SM6225 (khaje), Adreno 610, 4 or 6 GB RAM, UFS. The phone runs
Denial on linux-perpetua from slot A, from the image every phone shares
(`image/`), on `userdata`. boot_a holds the kernel, after it the early
userspace as its ramdisk, and after that the tail: modules, the firmware the
tail carries and boot/tail/. vendor_boot_a stays as Motorola's factory
package ships it.

The kernel replaces the bootloader's device tree with its own (FDT
handoff); the bootloader picks the stock vendor_boot tree (root
"qcom,khaje", msm-id 0x206/0x24a, board-id 0 0) and hands over the Bluetooth
and Wi-Fi addresses in its boot arguments. Android boot header v3, as on the
phones launched with Android 12: the bootloader loads vendor_boot's ramdisk
(Android's first stage and modules) followed by boot's, so phonewave's /init
is the one that runs, with Motorola's command line, which the bootloader
needs (it does not start a kernel without it). The tail is in the page after
boot's ramdisk, which the early userspace finds from the header's sizes
(phonewave 3e7be4d and later). `boot/build-boot.sh` takes a
linux-perpetua-build release of the kernel (`devices/hawao`) and the ramdisk
of an init_boot image of `image/init-boot`, and packs them with the tail on
the stock boot.img's header with linux-perpetua's `devices/boot/android-gki
--ramdisk --tail`, the kernel uncompressed, with the AVB footer.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/hawao`, all
from Motorola's factory package XT2233-2_HAWAO_RETEU_13_T2SES33.73-23-2-15
except ath10k's firmware-5.bin: stock/ its boot.img (96 MiB, unsigned AVB
footer), the template of the header and footer, and its vendor_boot.img, the
rollback of vendor_boot_a; firmware/tail/ the firmware the tail carries,
laid out as its firmware/: the WCN3988's Bluetooth patch and NVMs
(BTFM.bin), the AW88261 parameters and SQE microcode (the vendor partition
in super), the ath10k board data (bdwlan_hawao_ipa.bin of NON-HLOS.bin in
radio.img), and linux-firmware's ath10k firmware-5.bin (Android has none);
boot/ the built images. `image/init-boot` takes busybox and dropbearmulti
from the vault's image/initramfs-bin/.

The ADSP, CDSP, modem, GPU zap, IPA and WLAN firmware stay in the booted
slot's `modem` partition (ext4, `image/`, Android's /vendor/firmware_mnt):
`boot/tail/stock-firmware.conf` binds its folder over
firmware/qcom/sm6225/motorola/hawao, where the device tree asks for the
split `.mdt` files. Squashed, they would not fit beside the kernel in the
96 MiB partition.

Building: `boot/build-boot.sh N INIT_BOOT [--name NAME]` packs release
`devices-N-hawao` of `$PERPETUA_BUILD`, built first when it is missing
(`devices/README.md`, "A kernel release"), and writes the vault's
boot/boot-NAME.img, NAME defaulting to N. Needs avbtool, unpack_bootimg and
mkfs.erofs (erofs-utils). A new init_boot needs a new boot image.
`image/init-boot` builds fastboot.c static with aarch64-linux-gnu-gcc, which
needs a C library for the target: on a host whose cross compiler has none
(Fedora's), pass it an Arch Linux ARM sysroot with `--sysroot`.

## Partitions

- Never switch the active slot (a), and never write vbmeta, dtbo,
  bootloader, firmware, modem, persist, EFS or calibration partitions.
- `boot_a` is the only boot-chain partition the images go to;
  vendor_boot_a keeps the factory package's, which is also its rollback
  (the vault's stock/vendor_boot.img).
- `userdata` holds the root. Do not boot Android: it would format it.

The lock PIN is in TrustZone (`boot/tail/phone.conf`, `gatekeeper=qseecom`):
its service keeps its files under `data/` of persist, as stock does, and writes
RPMB. Back up persist before setting the first PIN. A phone that already has a
software PIN needs `~/.local/state/denial/lock-pin` moved aside first.

## Encryption

The tail's `keymint=qcom-qseecom` turns on the disk-key Keymaster in
`keymaster64` (4.1, over `/dev/qseecom_app`), and `keymint.conf` gives it the
versions stock's HAL sends: the system's Android 13, not the vendor image's
11, and the 2025-06-01 patches. The home and the phone's own folders are
encrypted under the PIN's key (`services/encryption/phonewave-encryption`,
which also says how to turn it on). UFS inline crypto (ICE v3.1.0) does the
contents.

- `qseecom-secure-storage` answers the TA's time listener (0xb). Without it
  GENERATE_KEY fails with -49.
- `os_patchlevel_yyyymm=1` keeps the OS patch level as stock's HAL sends it
  (`202506`). Keys are bound to it: with a later value the TA wants them
  upgraded, and an upgraded key does not open with the old value.
- The TA takes a key only after Gatekeeper verified its user once since
  boot: BEGIN answers -26 before that, and -33 for a key made before it.
- An encrypted phone needs a boot image with this tail and a
  `phonewave-keymint` with the `qcom-qseecom` backend: without either the PIN
  does not open the folders. The data stays, and opens again once both are
  back.

## Fingerprint

The side sensor is a Chipone one or an Egistec one; only the Chipone works
(`boot/tail/fingerprint/sensor.conf`, `services/fingerprint/chipone`). Stock
writes which one a phone has to persist's `fps/vendor_id`.

## Installing

On a phone that runs the factory package
(XT2233-2_HAWAO_RETEU_13_T2SES33.73-23-2-15, its flashfile.xml), from the
bootloader (Volume Down + Power from power-off; `reboot bootloader` boots
normally on this phone, which has no reboot-mode node), write the root to
`userdata` as `image/README.md` describes, then:

```sh
fastboot flash boot_a boot-NAME.img
fastboot reboot
```

A phone whose vendor_boot_a is not the factory package's gets it back first:
`fastboot flash vendor_boot_a stock/vendor_boot.img`.

`fastboot boot boot-NAME.img` starts a kernel without writing it, but the
early userspace then finds no modules: it mounts them from the boot
partition that holds the running kernel's.
