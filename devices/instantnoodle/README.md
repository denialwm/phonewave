# OnePlus 8 (instantnoodle)

The Snapdragon 865 OnePlus 8 boots a v2 Android image. ABL selects a tree
from the phone's own boot image and applies the slot's DTBO. Perpetua
matches `qcom,kona` and `androidboot.prjname=19821` and hands off to its
built-in tree. The boot partition also holds the ramdisk and the modules
packed by `image/boot-tail`. There is no separate init_boot partition.

## Build

Follow [the kernel release layout](../README.md#a-kernel-release).
Set `PHONEWAVE_KERNEL` to the matching linux-perpetua checkout.
The private vault under `$PHONEWAVE_VAULT` holds these inputs.

- `image/initramfs-bin/{busybox,dropbearmulti}` for `image/init-boot`.
- `instantnoodle/stock/boot.img`, the phone's original 96 MiB boot image
  with its multi-DTB and unsigned AVB footer.
- `instantnoodle/firmware/tail/qcom/{a650_gmu.bin,a650_sqe.fw}` and
  `instantnoodle/firmware/tail/qcom/sm8250/OnePlus/a650_zap.mbn`. The
  built-in display driver also needs these in the initial ramdisk.
- The rear sensors' register settings, extracted from the phone's
  read-only ODM tree. The three files stay in the vault.

From the Phonewave checkout, with `ODM_ROOT` pointing to the mounted
tree and `RELEASE` to the kernel release directory, prepare the camera
files once. Check the firmware against the device before recording its
hashes in a new `tail.sha256`.

```sh
device=devices/instantnoodle
fw=$PHONEWAVE_VAULT/instantnoodle/firmware
"$device/boot/camera-tables" "$ODM_ROOT" "$fw/tail/qcom/sm8250/OnePlus"
(cd "$fw/tail" && set -C && find qcom -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > ../tail.sha256)
"$device/boot/build-boot.sh" "$RELEASE" "$OUTPUT"
```

The build checks the firmware manifest, uses `image/init-boot --ramdisk`
and the kernel's `devices/boot/android-v2` adapter, then refreshes and
verifies the unsigned boot hash. It does not access the phone.

## Root filesystem

Install the contents of `rootfs/` in the target root, along with the
standard Phonewave packages for dmail, tqftpserv, steinerd, hexagonrpcd,
Braun and ALSA UCM. The boot tail selects dmail and the SDSP sensor
service through `phone.conf`.

The external SDX55M boots over PCIe. `modem-setup` starts tqftpserv,
waits for QRTR 4096 version 3, then starts `sdx55m.service`. Its loader
reads the active slot's modem partition, stages the boot files and
profiles in `/run/sdx55m` and handles Sahara and EFS sync over MHI.
The firmware link in `rootfs/` points to the staged SBL. Registration,
calls, SMS and data use dmail. See `boot/tail/dmail/device.toml` for
the data interface and QMAP settings.

Build the loader with Go. `TARGET` is the staged root filesystem.

```sh
cp -a rootfs/. "$TARGET/"
(cd modem/radio && CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath \
  -o "$TARGET/usr/lib/dmail/sdx55m" firmware.go radio.go sahara.go)
```

## Cameras

| Button | Sensor | Readout |
| --- | --- | --- |
| .7 | Sony IMX481 | 4656 × 3496, ultrawide |
| 1× | Sony IMX586 | 4000 × 3000, main |
| 2× | Sony IMX586 | Centre crop of the main sensor |
| Macro | GalaxyCore GC2375 | 1600 × 1200, fixed focus |
| Front | Sony IMX471 | Front-facing sensor |

The sensor drivers and the LC898217XC actuator build with the kernel.
The two Sony rear modules get their focus limits from their own read-only
EEPROM cells. The IMX481 uses the full field of view at a 659.2 MHz link
frequency. Braun reads the roles from `boot/tail/braun/` and gain curves
from `/usr/share/braun/sensors/`. OIS and phase-detection autofocus are
not implemented.

See [Goodix G5](fingerprint/README.md) for the fingerprint interface and
the remaining dependencies.
