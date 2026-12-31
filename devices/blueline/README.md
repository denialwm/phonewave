# Google Pixel 3 (blueline)

Qualcomm SDM845 (Snapdragon 845), 1080x2160 LG SW43408 OLED at 60 Hz, ST
FTS5 touchscreen, Cirrus CS40L20 haptics, 4 GB RAM, UFS. WCN3990 Wi-Fi and
Bluetooth sit behind the modem; the WCD9340 codec and two CS35L36 amplifiers
carry audio; three cameras (IMX363 rear, two IMX355 front) hang off CAMSS.

Denial runs linux-perpetua from `boot_a`; `boot_b` is the way back. The
bootloader is unlocked. The boot image is an Android header version 2
(kernel, ramdisk and DTB in `boot`, no `init_boot`), so `device.toml` says
`boot=android-v2`.

## Boot image

`build-boot.sh N` builds release `devices-N-blueline`, packs its modules and
`boot/tail/` with `image/boot-tail`, writes the early userspace with
`image/init-boot --ramdisk`, and packs the result with linux-perpetua's
`devices/boot/android-v2`.

```sh
devices/blueline/boot/build-boot.sh N [--name NAME] [BUILD-OPTIONS...]
```

It reads `PERPETUA_BUILD`, `PHONEWAVE_KERNEL` (the linux-perpetua checkout,
for `devices/boot/`) and `PHONEWAVE_VAULT` (the `blueline/` vault folder).

The vault holds:

| Path | What |
|---|---|
| `backups/boot_a.img` | factory `SP1A.210812.016.C2` boot image: header/AVB/DTB template |
| `firmware/tail/firmware/` | firmware tree the tail installs |
| `firmware/tail/SHA256SUMS` | hashes of the files above |

## Status

Works on the phone: display, touch, UFS, USB, Wi-Fi and Bluetooth, modem
online and RmNet data, audio, all three cameras, SLPI sensors, charging.

Pitfalls specific to this phone:

- `super` is retrofitted: there is no `super` partition; the dynamic
  partitions live on `system_a`/`system_b`. `sensors=sdsp` (SLPI) and
  `stock-sensors`'s retrofit fallback read the vendor/odm files from there.
- the modem firmware sits in the `modem` partition as plain FAT16
  (`image/modem.mdt` and segments); Google's factory `radio-*.img` wraps the
  same filesystem in an FBPK header, but fastboot writes only the inside.

Still open:

- the CS40L20 haptics, P9221 wireless charger and the qseecom/FPC1270
  fingerprint are out-of-tree (`blueline-extras`); their tail and
  `phone.conf` entries wait on packaging
- suspend/s2idle is not verified
