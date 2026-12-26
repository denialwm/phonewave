# Sony Xperia 1 V (pdx234)

Experimental support for **XQ-DQ72, Customized TW, 67.2.A.3.178**. This is
the userspace companion to [linux-perpetua #142](https://github.com/denialwm/linux-perpetua/pull/142).
See [Features](../../FEATURES.md#pdx234-sony-xperia-1-v-sm8550) for the results
on development images and the integrated build.

## On-device validation

On 2026-12-19 the XQ-DQ72 booted Denial 0.7.5 on slot B with the kernel
from linux-perpetua #142 at `a9bd7410e`. The integration image used an
embedded initramfs, the existing slot's boot header and rollback index,
and the rebuilt userspace components mounted from the boot tail. The
test retained the installed root filesystem. The unmodified image from
`build-boot.sh` and the shared init_boot path still need a boot test.

The owner confirmed fingerprint unlock with the optional ET617/QTEE
stack. A typed credential is still required for the first unlock after
boot. The test also confirmed a 1644 × 3840 output at about 120 Hz,
main and ultrawide JPEG capture, and an HTTPS request over Wi-Fi.

## Build on the host

Use a [kernel release](../README.md#boot-images) with the pdx234 drivers
and built-in DTB. Build the matching vendor `firmware/a740_zap.mbn` into
the kernel under `qcom/sm8550/Sony/yodo/a740_zap.mbn`. The stock firmware
mount covers that directory at runtime. Keep the stock vendor, modem and
sensor registry available to Phonewave. Use matching firmware on the
selected slot.

Prepare the following inputs outside the checkout. All paths are relative
to `$PHONEWAVE_VAULT/pdx234/`.

| Path | Input |
| --- | --- |
| `stock/boot.img` | Original Sony boot image for the header and footer |
| `stock/libcammw.so` | Original camera library for the kernel tree's mode extractor |
| `snapshot/files/vendor/` | Files named in [vendor.sha256](boot/vendor.sha256), with relative paths intact |
| `snapshot/files/vendor/firmware_mnt/image/` | DSP files named in [stock-firmware.sha256](boot/tail/stock-firmware.sha256) |

Use a Phonewave builder with Python 3.11+, GNU m4, alsatplg, erofs-utils,
an AArch64 GCC toolchain with static libc and the kernel tree's Android
image tools. Set `CROSS_COMPILE` if the prefix differs from
`aarch64-linux-gnu-`. From the root of Phonewave run

```sh
export PHONEWAVE_KERNEL=/path/to/linux-perpetua
export PHONEWAVE_VAULT=/path/to/private-inputs
image/pack braun alsa-ucm-phonewave
devices/pdx234/boot/build-boot.sh /path/to/release /path/to/new/boot.img
```

Include both rebuilt packages in the Denial root filesystem. The boot
builder stages firmware, builds the WCN7850 board file, camera modes,
audio topology and shutter listener, verifies the EROFS tail and packages
an unsigned boot image. It neither installs packages nor flashes a phone.
Keep the output private. A matching early userspace and root filesystem
are separate requirements. The development kernel used for build checks
had an embedded initramfs. Booting with the shared init_boot still needs
validation. Replacing userdata erases the previous installation.

## Optional components

Use a space-separated list in `PDX234_FEATURES`. An unset list builds
the base image. A requested component with missing inputs fails the build.
Keep the private inputs, build directories and outputs outside this checkout.
Use absolute paths.

```sh
export PHONEWAVE_DEPENDENCIES=/path/to/dependencies
export PHONEWAVE_SYSROOT=/path/to/arch-arm64-root
export PDX234_KERNEL_BUILD=/path/to/perpetua-output
export PDX234_FPRINT_CROSS=/path/to/arm64-meson.ini
export PDX234_FEATURES="fingerprint dap nfc modem"
image/pack fingerprint-phonewave braun alsa-ucm-phonewave
devices/pdx234/boot/build-boot.sh /path/to/release /path/to/new/boot.img
```

For `modem`, see the [radio build and test notes](modem/README.md).
The option can be selected alone and requires three additional local
Sony partition images. It does not require Dolby or the fingerprint stack.

For both QTEE clients populate `$PHONEWAVE_DEPENDENCIES` with the
`quic-teec` and `QCBOR` source directories at the revisions in the
[Phonewave recipe](../../image/recipes/fingerprint-phonewave/PKGBUILD).
Use the same case as above. The fingerprint option also needs `minkipc`
at the recipe revision. The dependencies are read locally.

### fingerprint

Install the rebuilt `fingerprint-phonewave` and `libfprint-phonewave`
packages, plus fprintd in the target root. Provide the following inputs.

- `$PHONEWAVE_DEPENDENCIES/sony16-src` is the
  [Sony fingerprint HAL](https://github.com/sonyxperiadev/vendor-sony-oss-fingerprint/tree/0c8fd35ee1c706d4f29a66c5631bc8cebb48ea97).
  The build checks its [source manifest](../../services/fingerprint/egis/hal/sony.sha256)
  and prepares Linux sources in a temporary directory.
- `$PHONEWAVE_DEPENDENCIES/fprintd_1.94.5.orig.tar.bz2` is the upstream
  release archive as packaged by Debian. Use the Meson cross file from
  the fingerprint recipe with the target libfprint, GLib and Polkit development
  files available. The C++ compiler must support C++20 and static linking.
- `$PHONEWAVE_VAULT/pdx234/fingerprint/egisap.mbn` is the signed stock
  vendor firmware from `/vendor/firmware/egisap.mbn`.

The side reader uses the `egistec,et603` control interface and checks for
ET617. The boot tail selects hardware contact, a UFF worker, the QTEE
Gatekeeper socket, wall clock and two storage listeners. The fprintd
override excludes the duplicate check from progress only for
`uff/pdx234-egis`. The duplicate check itself stays enabled.

**Persistent PIN state**

PIN setup can commit protected files to persist and
advance authenticated RPMB state. Restoring a boot image cannot roll that
back. The storage service does not program an RPMB key. Sensor templates
stay in the handset's private service directory. The first unlock after
boot still needs a typed credential.

### dap

Place the unmodified ARM64 files in
`$PHONEWAVE_VAULT/pdx234/dap/` under the basenames in
[runtime.sha256](../../services/audio/pdx234/dap/runtime.sha256).
They come from the matching system, system_ext and vendor lib64 trees,
vendor soundfx, the Android runtime APEX (linker64 and Bionic), and
vendor's `etc/dolby/dax-default.xml`. The builder needs ALSA headers and
libasound for the target. It compiles the Music speaker preset locally.

Only the protected speaker route uses the effect. Headphones stay direct.
The bridge checks the vendor license before processing. If setup or
processing fails, the PCM returns to direct samples. Run
`/run/pdx234-dap/dolby off` or `on` as the desktop user before opening
a new stream. This build leaves out the test handset's channel correction.

### nfc

Provide the matching configured kernel output tree and `Module.symvers`
in the release artifacts. The [external NCI module](nfc/pdx234_nci.c)
has no autoload alias. The oneshot service verifies the exact DT node and
queries QTEE ownership before loading it. Registration leaves RF off.
An administrator can request two seconds of NFC-F presence detection with
`sudo python3 -I -B "/usr/lib/modules/$(uname -r)/libexec/nfc-presence.py"`.
This reports a target event only. Card data exchange, secure element
access, payments and wallet integration are unsupported.

## Board integration

- The boot tail selects the connected 1644×3840 DSI panel at scale 4,
  stages ADSP sensor metadata under `/run`, and adds the torch rule.
  The stock registry and live platform must match before sensor startup.
- The s2idle override requires the expected wake sources and respects
  local sleep policy. The boot helper restores UPower's 75/80 thresholds
  only for an existing opt-in when the end threshold has reset to 100.
  On this handset the driver can read back 0/80. With a zero start value,
  `qcom_battmgr_threshold_follow()` uses the end value minus five percentage
  points. Accepting this readback allowed the restore service to finish
  and slot B to be marked successful. The full charge cycle was tested on B2.
- The CS35L45 service opens the internal TA partition read-only. It reads
  record headers and six audio fields, verifies both calibration triplets
  and checks the protection DSPs with muted PCM. UCM exposes the speakers
  only after the readiness check. No calibration values ship here.
  The user service limits the internal speaker sink to unity gain.
- Braun uses the Sony board identity for autofocus, optical zoom, orientation,
  tone mapping and stream recovery. A full press of the camera key launches
  Camera as the active unlocked local user.

## Checks and limitations

Run `devices/pdx234/tests/check` with a host C compiler and ShellCheck,
then `make -C services/camera/braun check`. The first command uses fixtures
and the shared Phonewave image tests. Neither command needs a phone.

For the optional components run these checks on the host with the above
dependencies, Clang, GLib development files and matching libfprint headers.
Set `FPRINT_INCLUDE` if the latter are outside `/usr/include/libfprint-2`.

```sh
services/fingerprint/egis/check
services/fingerprint/egis/progress/check
services/audio/pdx234/dap/check
```

The last test uses an ALSA file sink. Supply a locally built
`pdx234-dap` directory as its argument and set `QEMU_AARCH64` to compare
the effect against the ARM64 reference and check the off switch.

The topology compiler reports unresolved endpoints for
`RX_CODEC_DMA_RX_0 Playback`, `Senary MI2S Playback` and
`VA_CODEC_DMA_TX_0 Capture`. The binary matches the development topology
byte for byte. The integrated build passed muted playback and restored
the original microphone route after selecting the video input. Audible
playback and live recording with this profile remain unverified.

The base profile keeps dmail off. Without Sony QMS, MPSS can stop
responding around 312 seconds after boot. With the optional runtime,
SIM1 home-network IPv4 worked in short tests on a development image.
Voice, SMS, VoLTE, GNSS and unattended routing remain unverified.

System rotation has
frozen the compositor during the transition even without a USB camera.
Keep auto-rotation off for now. A coloured rectangle can appear beside
the SONY logo before Linux takes over and disappears on the desktop.
The cause is unconfirmed and no persistent display effect was observed.

The [Sony USB viewer and Xperia video recorder](https://github.com/denialwm/denial-apps/pull/15)
are separate applications. Stock binaries, individual calibration, biometric
data, development remote access and images are excluded from this repository.
