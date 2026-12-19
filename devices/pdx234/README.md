# Sony Xperia 1 V (pdx234)

Experimental support for **XQ-DQ72, Customized TW, 67.2.A.3.178**. This is
the userspace companion to [linux-perpetua #142](https://github.com/denialwm/linux-perpetua/pull/142).
See [Features](../../FEATURES.md#pdx234-sony-xperia-1-v-sm8550) for earlier
on-device results and outstanding tests. This packaging has only been
checked on the build host.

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

## Board integration

- The boot tail selects the connected 1644×3840 DSI panel at scale 4,
  stages ADSP sensor metadata under `/run`, and adds the torch rule.
  The stock registry and live platform must match before sensor startup.
- The s2idle override requires the expected wake sources and respects
  local sleep policy. The boot helper restores UPower's 75/80 thresholds
  only for an existing opt-in when the end threshold has reset to 100.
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

The topology compiler reports unresolved endpoints for
`RX_CODEC_DMA_RX_0 Playback`, `Senary MI2S Playback` and
`VA_CODEC_DMA_TX_0 Capture`. The binary matches the development topology
byte for byte. Repeat playback and capture tests with this UCM profile.

Cellular service and GNSS are unavailable. MPSS can stop responding about
312 seconds after boot. The profile leaves dmail out. System rotation has
frozen the compositor during the transition even without a USB camera.
Keep auto-rotation off for now. A coloured rectangle can appear beside
the SONY logo before Linux takes over and disappears on the desktop.
The cause is unconfirmed and no persistent display effect was observed.

The separate ET617 secure storage and fingerprint stack, NFC controller
module, proprietary Dolby processing, USB viewfinder and recording apps
are outside this draft. The stock files, per-unit data, development remote
access and test images are excluded.
