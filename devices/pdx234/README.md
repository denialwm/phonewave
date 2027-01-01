# Sony Xperia 1 V (pdx234)

Experimental XQ-DQ72 support for [linux-perpetua #142](https://github.com/denialwm/linux-perpetua/pull/142).
The initial kernel targets 1644 × 3840 at 60 Hz. This recipe builds a boot
partition image only. It does not install a root filesystem or flash a phone.

## Host build

Prepare a pdx234 kernel release as described in the [device guide](../README.md).
Set `PHONEWAVE_KERNEL` to that kernel checkout and `PHONEWAVE_VAULT` to a
private directory. The following files come from the owner's Sony Android 15
build 67.2.A.3.178, Customized TW, relative to `$PHONEWAVE_VAULT/pdx234/`.

- `stock/boot.img` — unmodified Android boot partition template.
- `snapshot/files/vendor/firmware/` — `a740_sqe.fw`, `gmu_gen70200.bin` and
  `a740_zap.mbn` from vendor.

Run from the repository root with the Android GKI packaging tools and
erofs-utils on PATH. Choose a new output path.

```sh
devices/pdx234/boot/test-stock
devices/pdx234/boot/build-boot.sh /path/to/kernel-release /private/output/boot.img
```

Keep the resulting image private. The GPU files are local inputs. During
early boot Phonewave mounts the selected slot's modem partition read-only
and binds the ADSP and CDSP files individually, leaving the GPU zap shader
visible in the same directory. The DSP manifest describes the reference
firmware. A different stock build can have a different segment layout.

The shared initramfs, display, touch and boot on 7.4 still need device tests.

## Sound profile

The shared `alsa-ucm-phonewave` package includes this card's UCM files.
The initial kernel in #142 lacks the matching card and CS35L45 support.
Leave `PDX234_AUDIO` unset for that build. For the audio bring-up, use
`PDX234_AUDIO=1` only with a kernel providing the XperiaPDX234 card,
its AudioReach routes, and both CS35L45 amplifiers. The host needs m4 and
alsatplg. The four stock protection files in `audio/vendor.sha256` come
from the same vendor tree. On the phone the tools require Python 3,
alsa-utils and pactl.

At boot the service reads the device's own calibration, checks both DSPs
with muted playback and creates a volatile readiness flag. UCM hides the
speaker route until that check passes. No calibration is copied into the
image. Keep the speaker output disabled if protection fails.

Offline checks from the repository root, with alsa-ucm-conf installed:

```sh
python3 -B devices/pdx234/audio/test_calibration.py
devices/pdx234/audio/test-ucm
```
