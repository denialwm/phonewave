# Lenovo Idea Tab Pro (tb373fu)

MediaTek MT6897 (Dimensity 8300, labelled MT8792), Mali-G615, 8 GB RAM,
256 GB UFS, Wi-Fi only. Perpetua's first MediaTek device. Runs the shared
Phonewave Arch Linux ARM image on `userdata` with `linux-perpetua` on
`boot_b` (with an erofs modules/firmware tail) and the shared early userspace
on `init_boot_b`.

Private backups, firmware, the bootloader survey, the device record and the
port plan live in `$PHONEWAVE_VAULT/tb373fu` (default
`/mnt/development/denial-os/device-vault`). The reference source is in
`baseline-kernels/tb373fu/mtk-6.1`.

## Access

`ssh tb373fu` reaches the tablet over USB at `10.77.71.2` (shared Phonewave
USB gadget: ECM networking + ACM serial + FunctionFS fastboot);
`ssh tb373fu-wifi` reaches it over Wi-Fi (`192.168.1.33`).

## Flashing

- The tablet runs from slot `_b` and stays there. Never run
  `fastboot --set-active`; never write an `_a` partition.
- The bootloader ignores the A/B data in `misc`. Never write `misc`.
- Kernels go to `boot_b` (`phonewave/devices/tb373fu/boot/build-boot.sh N`
  builds `$PHONEWAVE_VAULT/tb373fu/boot/boot-N.img` with the erofs tail and
  AVB hash footer). Over SSH, stage to `/tmp/boot.img`, write to
  `/dev/disk/by-partlabel/boot_b` with `dd`, sync + drop caches, verify
  read-back SHA-256, and reboot immediately (since `boot_b` backs the
  mounted `/usr/lib/modules` erofs). `fastboot boot` is unsupported, and
  `fastboot flash` runs at about 320 KB/s (64 MiB takes 3.5 minutes).
- Shared Phonewave image updates write `init_boot_b` (rescue/early userspace)
  and `userdata`. Never write `vbmeta*`, `dtbo*`, `vendor_boot*`, bootloader
  or firmware partitions.
- The stock/reference `boot_b` backup stays in the vault (`backups/slot_b/`).

## Building a boot image

`boot/build-boot.sh N` packs release `devices-N-tb373fu` from
`linux-perpetua-build`: it verifies zero build warnings and runs
`devices/handoff/test`, builds an erofs tail containing the kernel modules,
`boot/tail/` (`phone.conf`, the fingerprint sensor), and device firmware
(`novatek_ts_fw_tm.bin`, `mediatek/tb373fu-wifi-nvram.bin`,
`arm/mali/arch11.8/mali_csffw.bin`), packs it onto the template `boot_b`
with `devices/boot/mediatek-lk --tail`, and AVB-signs the result into
`$PHONEWAVE_VAULT/tb373fu/boot/boot-N.img`.

## Charging and USB-PD

Perpetua drives USB-PD and buck charging natively:
- `mt6375` MFD (`i2c5`, `0x34` PMU / `0x4e` TCPC, EINT 7), `tcpci_mt6375`
  (USB-PD sink PDOs 5 V / 3 A, 9 V / 3 A, 12 V / 2.5 A), and
  `mt6375-charger` (buck charger, 14.5 V VBUS OVP, 4.50 V CV, 3.15 A ICHG,
  3.0 A AICR).
- `bq25980-charger` (`CONFIG_CHARGER_BQ25980=y`, passive VBUS OVP pass-gate
  mode) drives the UPM6720 charge pump (`0x65` on `i2c10`, EINT 10), raising
  its VAC1/VAC2 OVP from the 6.5 V POR default to 14 V and disabling its
  watchdog so 9 V / 12 V PD does not trip `ACDRV1`.
- `mm8013` fuel gauge (`0x55` on `i2c7`) reports capacity, voltage,
  temperature, and signed current (`current_now` positive while charging).

## Denial

Denial runs from the shared image's `denial` pacman package, on PanVK:
mesa-denial lets PanVK run on the G615's Valhall v11
(`image/recipes/mesa-denial/patches/`); the launcher finds panthor's render
node itself.

Perpetua has the touchscreen, the pen and the keys: power and volume-down
on the PMIC (`mtk-pmic-keys`), volume-up on the SoC keypad
(`mt6779-keypad`).

## PIN and encryption

The tail's `phone.conf` turns on the Beanpod TEE, its Gatekeeper and the
disk-key KeyMint (`tee=beanpod`, `gatekeeper=beanpod`, `keymint=beanpod`).
The home, Droidloom's data and the tablet's own folders are encrypted under
the PIN's key (`services/encryption`), with file contents through the UFS
inline crypto (root mounted `inlinecrypt`). The PIN was already in the
Beanpod Gatekeeper, so `phonewave-encryption setup` needed no reset. Vault
`boot/boot-572-tee.img` on `boot_b` is the first boot image with the
`keymint=beanpod` tail.

## Fastboot

The keys: Vol-Down + Power, held until fastboot appears. The tablet is
landscape-first, so the volume keys read swapped; if the long press boots
the kernel, hold the other volume key.

From Linux on the reference kernel, the reboot-mode driver has to be loaded
by hand, because the rootfs module allowlist blocks it:

```sh
M=/usr/lib/modules/$(uname -r)/kernel/drivers/power/reset
insmod $M/reboot-mode.ko
insmod $M/syscon-reboot-mode.ko
systemctl reboot --no-block --reboot-argument=bootloader
```

Fastboot shows up on the host after about 15 seconds (`0e8d:201c`);
`fastboot reboot` returns SSH after about 30 seconds.

## Recovery

If a `boot_b` image does not come back:

1. Enter fastboot with the keys (see Fastboot).
2. `fastboot flash boot_b` with the vault's `backups/slot_b/boot_b.img`.
3. `fastboot reboot`.

The bootloader may fall back to slot A on its own; that is not relied on.

`tools/phone-preloader-fastboot` (Phonewave's) asks the preloader for fastboot over its
serial port (`0e8d:2000`, open for about three seconds at the start of
each boot). Untested.

## Boot chain

Android boot header v4. `boot` holds only the kernel (legacy LZ4).
`vendor_boot` holds the ramdisk, the DTB (in a DT table) and
`bootopt=64S3,32N2,64N2`; `dtbo` holds one overlay. Stock `boot` carries two
AVB layers, an inner GKI vbmeta and an outer Lenovo one. The reference
`boot_b` has one footer signed with a test key, and every image written
there keeps it valid.
