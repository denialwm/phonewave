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
