# Xiaomi Pad 6 Pro (liuqin)

The tablet is an SM8475 (Snapdragon 8+ Gen 1) Wi-Fi tablet with an 11-inch
Novatek NT36532 1800x2880 120 Hz panel, four CS35L41 speakers, a WCD938x
microphone path, an S5KJN1 rear camera with a GT9764 focus actuator, and
an IMX596 front camera. The
kernel is linux-perpetua's `liuqin` device
(`arch/arm64/boot/dts/qcom/sm8475-xiaomi-liuqin.dts`). What works and what
does not is in [FEATURES.md](../../FEATURES.md).

## Boot chain

The bootloader is Android 12's GKI boot chain. There is no `init_boot`
partition: `boot_a`/`boot_b` are 192 MiB and hold the kernel, the legacy-LZ4
ramdisk carrying the shared early userspace (`image/init-boot`), and then the
erofs tail that `image/boot-tail` packs. The boot image keeps the stock
version 4 header, AVB properties and unsigned hash footer; `vendor_boot_a/b`
and `dtbo_a/b` remain stock. The early userspace finds the tail from the
kernel and ramdisk sizes in the boot header and mounts it at
`/usr/lib/modules`.

The tablet has no exposed serial console. The bootloader's framebuffer is
used as `simplefb` until MSM DRM takes the panel over. The device tree
replaces the bootloader's tree through the `qcom,cape`/`qcom,capep`/
`qcom,mtp` fdt-handoff description.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/liuqin`:

- `stock/boot.img`, the tablet's own boot image, the template of the header
  and AVB footer (SHA-256
  `2a87be6a26289697c77e0f63650b88f589a0072c21cb8ea7391febdab67315a8`);
- `firmware/tail/`, the non-stock firmware closure laid out as the tail's
  `firmware/`, with `SHA256SUMS` in `firmware/SHA256SUMS`;
- `boot/`, the built images and their `SHA256SUMS`.

The shared vault also needs `image/initramfs-bin/{busybox,dropbearmulti}` for
`image/init-boot`.

## Build

`build-boot.sh N [--name NAME] [--dev-access] [--rescue] [BUILD-OPTIONS...]`
uses the linux-perpetua release in
`$PERPETUA_BUILD/releases/devices-N-liuqin/` when its `manifest.json` exists
and builds it only when it is missing (`$PERPETUA_BUILD/tools/devices-build
liuqin N`, see [devices/README.md](../../devices/README.md), "A kernel
release"):

```sh
PERPETUA_BUILD=... PHONEWAVE_KERNEL=... PHONEWAVE_VAULT=... \
    devices/liuqin/boot/build-boot.sh N --name NAME
```

`--dev-access` and `--rescue` go to `image/init-boot`, the rest to
`devices-build`. It checks the template hash, the release's
`CONFIG_BUILTIN_DTB_NAME`
(`qcom/sm8475-xiaomi-liuqin`), the vault tail hashes and that the tail
contains no per-unit firmware. It copies `boot/tail/`, writes the firmware
closure, builds the speaker topology, packs the erofs tail, builds the
early userspace ramdisk, and writes
`$PHONEWAVE_VAULT/liuqin/boot/boot-NAME.img` (a used name is refused).

The firmware tail carries the device-generic non-stock closure from
`OS2.0.6.0.VMYCNXM`: Adreno 730 zap/SQE/GMU, Iris `vpu20_4v.mbn`, WCN6855
Wi-Fi (ath11k) and Bluetooth (qca), Novatek NT36532 touch firmware,
regulatory database, and the eight generic Cirrus CS35L41 speaker-protection
`.wmfw`/`.bin` tunings
(`cirrus/cs35l41-dsp1-spk-prot-10251826-{tl,tr,bl,br}.{wmfw,bin}`).
The SM8475 ADSP, CDSP and SLPI images are not copied into the tail:
`boot/tail/stock-firmware.conf` mounts the booted slot's stock `modem`
partition read-only at `modem` and binds its `image` folder at
`qcom/sm8475/liuqin/dsp`, with `required` listing the DSP images and hashes
in `boot/tail/stock-firmware.sha256`. The liuqin device tree names the DSP
firmware at `qcom/sm8475/liuqin/dsp/{adsp,cdsp,slpi}.mdt`; the GPU zap
shader remains in `qcom/sm8475/liuqin` beside that folder. The same
partition's FPC1264 TA (`fpcliu.mdt` and `.b00`-`.b08`) is bound file by
file at `qcom/sm8475/liuqin/fpc`, where the device tree and the fingerprint
sensor configuration expect it.
Per-unit files never go into the public repository or vault tail:
`cs35l41-protection` reads the unit's CAL_R values straight from the
`persist` partition's `audio/crus_calr.bin` (4 x 4-byte little-endian
TL/TR/BL/BR), and the fingerprint TA (`fpcliu`) stays in the stock `modem`
partition. The build stops if either is in the tail.

The touchscreen driver is a module, so it loads from the boot tail after
the root is mounted and `firmware_class.path` points at the tail's
`firmware/`; the GPU and panel drivers are built in, but the GPU firmware
is loaded when userspace opens `/dev/dri/renderD128`, also after the tail
is mounted.

### Audio topology and UCM

The four CS35L41 amplifiers (TL/TR on I2C15, BL/BR on I2C17) play
48 kHz, four-slot, 32-bit-slot S24_LE TDM from `TERTIARY_TDM_RX_0`. The
capture link records WCD938x AMIC1 through `TX_CODEC_DMA_TX_3`. The topology
is generated from `devices/liuqin/audio/liuqin-speakers.m4`, which expands
Phonewave's shared AudioReach m4 macros (`services/audio/topology`) into an
`alsatplg` `.conf`; m4 is only the topology source preprocessor, not a
runtime component. The script changes one legacy TDM sink
`AR_TKN_U32_MODULE_ID` from `0x0700117C` to `0x0700100E` and checks that the
resulting `qcom/sm8450/Xiaomi-Pad-6-Pro-tplg.bin` is 11,044 bytes with SHA-256
`4a63353fc3a2da13d76a655533dda58fe7360a0de1fdc4fefc1393fb2a6e1b6c`. The
topology carries the legacy TDM interface values, optional clock attribute and
Q27/32-bit S24_LE storage as module tokens, so the kernel's generic AudioReach
path stays unchanged for other boards.

The UCM profile `sm8450/Xiaomi-Pad-6-Pro` provides two card profiles over the
same `liuqin_speaker` PCM: `HiFi` (default, stock stereo RX pair 0/1 with
all four amplifiers and stereo FL/FR) and `HiFi Quad` (optional true 4.0
FL/FR/RL/RR with per-amplifier ASPRX slot positions TL 0/1, TR 1/0,
BL 2/3, BR 3/2). Both wait for `/run/liuqin-speakers/ready`, which
`cs35l41-protection` creates after loading the protection DSP and verifying
the unit's persist calibration; without it the amplifiers stay muted.

### Display

The liuqin NT36532 panel mode list offers 60, 90 and 120 Hz on kernels
with the liuqin panel compatible. The default is 120 Hz. At 60 Hz the
panel uses a longer vertical front porch. At 90 Hz it keeps the 120 Hz
vertical timing and extends the horizontal front porch to 250 pixels per
DSI link.

### Cameras

braun finds the rear S5KJN1 (4080x3060, GRBG, CSIPHY3) with its GT9764
focus motor and the front IMX596 (2592x1952, RGGB, CSIPHY2). Sensor profiles
are in `services/camera/braun/sensors/`: S5KJN1 gain is `code / 1` (codes
1..64, auto exposure capped at 16x), IMX596 gain is
`1024 / (1024 - code)` (codes 0..1008, cap 16x). The tail calibrates the rear
camera as `main` and its focus travel as `0..1023` starting at 511.

Both modules use the stock AWB daylight and blackbody references, the bright
non-flash IPE CC13 matrices and three BPS LSC41 shading grids. The grids
cover the full sensor and average the two greens. The stock stream-on word
at 0x0100 enables both flips. Linux leaves both off, so the grids are turned
180 degrees in sensor space. The portrait corrections are 270 degrees
clockwise for the rear camera and 90 for the front. Only the front preview
is mirrored. These are module profiles without individual EEPROM trims.

The IMX596 uses centre-weighted exposure to favour a subject against a
bright background. The rear module retains whole-frame metering. Both
modules enable spatial noise reduction for preview and JPEG in their
`braun/<id>.isp` files. These options require a braun with processing
profile support. At higher gain, stable preview pixels are averaged over
two frames after focus and exposure settle. JPEG uses its own burst.
The rear lens is scored on the third frame after each move. The front
module has fixed focus.

The tail's `braun/orientation` selects steinerd for automatic rotation of
both previews and photos. This needs a braun with orientation support.
Older versions still use the portrait correction and colour data.

`rootfs/usr/lib/modprobe.d/liuqin-camera.conf` orders `camcc_sm8450` before
`qcom_camss`.

### Fingerprint

The FPC1264 uses the shared FPC QSEECOM worker from Phonewave #125.
The kernel's `fpc-qsee` platform driver controls reset, interrupt and the
`pm8350c_l9` supply, loads the signed split `fpcliu` TA from the tail and exposes
`/dev/fpc_qsee` and `/dev/fpc_qsee_listener`. The worker selects the FPC1264
protocol from the bound device's `fpc,fpc1264` compatible.

The tail's `fingerprint/sensor.conf` selects `Worker=fpc-qsee`. The same worker
serves the plain-file and GPFS listeners through `/dev/fpc_qsee_listener`.
The existing `qseecom-secure-storage --rpmb-only` service handles RPMB and TIME
through `/dev/qseecom_app`, selected by `secure-storage=qseecom-rpmb` in `phone.conf`.
Gatekeeper remains `gatekeeper=qseecom`. A separate FPC resident service is
unnecessary. Each operation uses the shared worker's lifecycle and UFW1/UFF1
protocol.

Enrollment requires the Gatekeeper broker's authorization token. The FPC1264
TA checks that token again before committing enrollment. Verification uses a
fresh challenge and checks the TA's returned authentication envelope and the
matched template's membership in the loaded database. Denial's
`fingerprint.json` identifies the side sensor, which needs no display mark.
The opaque TA database remains at
`/var/lib/phonewave-fingerprint/fpc/user_0.db`, compatible with the earlier
worker. Existing templates are retained. A failed database load is reported
without replacing the stored file. Successful verification can save the TA's
normal template-learning updates to that database.

Tested on liuqin with Perpetua v7.4 using the shared worker, including existing
template discovery, standby suspend/resume/cancellation, and desktop fingerprint
unlock through fprintd. Fresh enrollment with this implementation, FPC1020
hardware regression and prolonged standby remain untested.

### Sensors

SLPI boots automatically through the kernel's resource init; the tail's
`phone.conf` sets `sensors=sdsp`, `steinerd=at-boot` and `rtc-offset=on`.
`phonewave-tail` links `hexagonrpcd@sdsp.service` and `steinerd.service`.
`hexagonrpcd-stock-sensors@sdsp` copies the stock vendor/odm sensor
configuration and the persist registry/factory data read-only into
`/run/hexagonrpcd`. steinerd reports the bmi3x0 accelerometer/gyroscope and
tcs3701 ambient light; the core currently reports no compass or proximity
sensor. No `steinerd/top` override is installed.

### Battery

Battery and USB charging state come from the ADSP's PMIC GLINK
`qcom_battmgr` (the battery model is `M81_8600mah`).

With Xiaomi charge hold support, the battery exposes `charge_behaviour`
and both charge control thresholds. UPower offers the Phonewave 75–80%
limit. With the limit off, selecting `inhibit-charge` in place of `auto`
asks the charger to power the tablet while holding battery charge. The
manual hold releases below 15% and resumes at 20% by default. The host
keeps the limit independently, so returning to `auto` still observes an
enabled limit. A computer USB port may supply less than the display and
SoC draw, in which case the battery still discharges.

### Clock

The PMK8350 PMIC RTC is enabled in the device tree because timestamps, TLS
and logs need a clock across boots. It counts from an arbitrary base and
Linux cannot set it (`settable = false` in `device.toml`), so the tail turns
on `rtc-offset` (`services/clock/rtc-offset`), which stores the offset in
`/var/lib/rtc-offset` and restores the clock before NTP answers.

### USB role

Perpetua v7.4 configures the controller for high-speed peripheral mode.
UCSI reports the port and partner while the USB network gadget stays
active. SSH over USB is the recovery and installation path. The tablet
does not need an early userspace role override.

A USB mouse worked through an OTG adapter on an earlier dual-role
7.3.7+ test kernel. The current configuration has no host mode.
DisplayPort alternate mode remains unverified.

## Install and partitions

The root runs from `denial` (`/dev/sda36` on this unit; slot A is active).
The shared Phonewave image goes on `denial` as described in
[image/README.md](../../image/README.md). Only write the active slot's boot
partition after checking `androidboot.slot_suffix` in `/proc/bootconfig`; this
tablet has no `init_boot`, so a changed early userspace requires a new boot
image.

Never write: the inactive slot's `boot`, `vendor_boot` or `dtbo`, the
partition table, `persist`, `modemst1`, `modemst2`, `fsg`, `fsc`, or the
`modem`, `dsp` and `bluetooth` partitions. Never switch the active slot. For
a temporary test, `fastboot boot boot-NAME.img` starts the image without
writing any partition.
