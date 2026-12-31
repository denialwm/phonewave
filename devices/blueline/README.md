# Google Pixel 3 (blueline)

Qualcomm SDM845 (Snapdragon 845), 5.5-inch 1080x2160 LG SW43408 OLED at
60 Hz, ST FTS5 touchscreen, Cirrus CS40L20 haptics, 4 GB RAM, UFS. The
WCN3990 Wi-Fi and Bluetooth sit behind the modem; the WCD9340 codec and two
CS35L36 amplifiers carry audio; three cameras (IMX363 rear, two IMX355
front) hang off CAMSS.

The phone runs linux-perpetua from `boot_a`; `boot_b` is kept as the way
back. The bootloader is unlocked. Boot is an Android header version 2 image:
kernel (LZ4), ramdisk and DTB in the `boot` partition, no `init_boot`; the
AVB footer is present but unsigned. `device.toml` records `boot=android-v2`.

## Boot image

`build-boot.sh N` builds release `devices-N-blueline`, packs its modules and
`boot/tail/` with `image/boot-tail`, writes the shared early userspace with
`image/init-boot --ramdisk`, and packs the result with linux-perpetua's
`devices/boot/android-v2`.

```sh
devices/blueline/boot/build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
```

It reads `PERPETUA_BUILD` (default `/mnt/development/denial-os/linux-perpetua-build`),
`PHONEWAVE_KERNEL` (the linux-perpetua checkout, for `devices/boot/`) and
`PHONEWAVE_VAULT` (default `/mnt/development/denial-os/device-vault`).

The vault's `blueline/` folder holds:

| Path | What |
|---|---|
| `backups/boot_a.img` | the factory `SP1A.210812.016.C2` boot image, the header/AVB/DTB template |
| `firmware/tail/firmware/` | the firmware tree the tail installs (GPU zap, ADSP/CDSP/SLPI, WLAN, audio, Bluetooth, haptics) |
| `firmware/tail/SHA256SUMS` | hashes of the files above |

The bootloader applies the phone's own blueline dtbo and copies the dtbo
root model/compatible onto the tree it passes. The kernel's `fdt-handoff`
matches that (`google,b1c1-sdm845`, `Google Inc. MSM sdm845 B1 DVT1.1`,
`androidboot.hardware=blueline`) and boots its built-in tree.

## Status

Work in progress. The kernel side is the linux-perpetua Pixel 3 series; this
folder registers the device and sketches the boot tail from the bring-up.

Works on the phone with the Pixel 3 kernel series:

- display, touch, UFS, USB (gadget, SSH over ECM)
- Wi-Fi (WCN3990 through the modem's WLFW/QMI services), Bluetooth
- modem online and RmNet data (IPv6 on the CMCC APN used for the test)
- audio (WCD9340 + CS35L36, PipeWire/UCM)
- three cameras (braun)
- SLPI sensors through hexagonrpcd + steinerd
- charging and battery

Still to sort out here:

- fold the bring-up's SLPI sensor setup into a `phone.conf` / tail-units
  line (`sensors=` is commented out until the SDM845/SLPI units are right)
- confirm the dmail IPA endpoint numbers (`dmail/device.toml` carries the
  bring-up values)
- confirm `image/stock-firmware` can read the modem partition's FBPK/FAT
  container (`stock-firmware.conf`)
- the CS40L20 haptics, P9221 wireless charger and `qcom_qseecom_mobile` +
  FPC1270 fingerprint drivers are out-of-tree
  ([blueline-extras](https://github.com/C-Fuego/blueline-extras)); the tail
  and `phone.conf` entries for them come once those drivers are packaged
- suspend/s2idle is not verified

## Hardware notes

- `boot_a` / `boot_b`: 64 MB each. No `init_boot`, no separate `dtbo`
  partition; the DTB is inside the boot image and the bootloader's dtbo
  overlay is applied to it.
- `super` is retrofitted (dynamic partitions): `system`, `vendor`,
  `product` and `system_ext` live in it.
- The factory image used for the port is `blueline-sp1a.210812.016.c2`,
  bootloader `b1c1-0.4-7617406`, baseband `g845-00194-210812-B-7635520`.
