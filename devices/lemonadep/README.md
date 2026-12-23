# OnePlus 9 Pro (lemonadep)

This target covers the Chinese LE2120, project 19815, with ColorOS
`LE2120_13.1.0.100(CN01)` (F.23). The [feature table](../../FEATURES.md#lemonadep-oneplus-9-pro-le2120-sm8350)
records the tests on an existing Denial Mobile 2026.12.20 installation.
Other OnePlus 9 Pro variants have not been tested.

**Do not rely on this build for calls, ringing or speaker output.** The UCM
profile supports local capture only. `Capture` and `Camcorder` use PCM 2 at
48 kHz with two and three channels respectively. On 2026.12.20,
`callaudio.service` keeps waiting for a `Voice Call` verb.

## Boot layout

The handset uses an unlocked bootloader and a dedicated `denial` root.
Keep the F.23 `vendor_boot` and `dtbo`. There is no `init_boot` partition.
The Android v3 `boot` partition holds the kernel with its built-in device
tree, a generic ramdisk and an EROFS filesystem packed by
[image/boot-tail](../../image/boot-tail). The kernel handoff keeps the
ramdisk and `androidboot.slot_suffix`. Early userspace mounts the modules
and firmware from the selected slot.

The tail also carries five Braun camera profiles, the dmail data path,
the SLPI registry, the clock offset and a helper for the two battery cells.
`sensors.tar` preserves the JSON timestamps that the DSP compares with its
registry. The optional `/usr/lib/modules/$(uname -r)/libexec/lemonadep-cells`
reads the cell voltages and gauge health on demand.

## Private inputs

Back up both boot chains and have a recovery procedure for the handset.
Keep all input files and generated images private and outside the source
trees. Use absolute paths. Export `PHONEWAVE_KERNEL` for the matching
linux-perpetua checkout, `PERPETUA_BUILD` for a build directory and
`PHONEWAVE_VAULT` for a private vault. See the [release layout](../README.md#boot-images).
If the kernel checkout has no `origin/perpetua/v7.3`, set `PERPETUA_BASE`
to the commit immediately before the device series.

Run the following from the Phonewave repository on Linux. With rooted
F.23 still running, ADB authorised and the original partitions intact, set
`SERIAL` to the ADB serial and `STOCK` to a new directory. Check the host
clock first. For a phone already running Denial, use the saved inputs.

```sh
D=devices/lemonadep
"$D/tools/read-boot-inputs.sh" "$SERIAL" "$STOCK"
"$D/tools/read-rtc-offset.py" "$SERIAL" "$STOCK/rtc-offset"
"$D/tools/read-sensor-files.py" "$SERIAL" "$STOCK/sensors"
```

The first tool reads `boot_b.img`, `modem_b.img`, `bluetooth_b.img` and
the selected vendor and persist files with checksums. Prepare the vault
once for either build below. `--installed` selects the inputs for an
installed root, including the per-handset RTC offset and sensor files.

```sh
D=devices/lemonadep
"$D/boot/prepare-vault.sh" "$STOCK" --installed
```

This creates `$PHONEWAVE_VAULT/lemonadep/` with `stock/boot.img`,
`firmware/`, `hexagonrpcd/`, `rtc-offset` and checksum lists. The tools
need Bash, Python 3.11+, GNU coreutils and tar, mtools, cpio, lz4, zstd,
kmod, erofs-utils, avbtool, unpack_bootimg, device-tree-compiler, dt-schema,
Clang/LLD and the kernel build dependencies.

## Build for the current shared image

Use a shared root with `braun`, `steinerd` and `alsa-ucm-phonewave` built
from this checkout. Supply AArch64 `busybox` and `dropbearmulti` in
`$PHONEWAVE_VAULT/image/initramfs-bin/` and an AArch64 cross compiler
for [image/init-boot](../../image/init-boot). This path has been built
and checked on the host. It still needs a boot test on the phone.

```sh
n=111
devices/lemonadep/boot/build-boot.sh "$n"
```

The builder reuses `$PERPETUA_BUILD/releases/devices-$n-lemonadep/`
when it has a manifest. Otherwise it runs `$PERPETUA_BUILD/tools/devices-build`
if present, or [boot/build-release.sh](boot/build-release.sh). It packs
`image/init-boot --ramdisk` and writes
`$PHONEWAVE_VAULT/lemonadep/boot/boot-$n.img`. Use a fresh number for
each changed kernel. For an existing release and a new output name, use
`boot/build-boot.sh RELEASE OUTPUT` from this directory. An optional
`--rescue` stops in rescue. The default build includes no developer SSH keys.

## Build for an existing Denial Mobile 2026.12.20 root

This is the path tested on slot B. Set `DENIAL_RELEASE` to the unpacked
2026.12.20 release containing `init_boot.img` and `userdata.img`.
The builder verifies both files, uses the release ramdisk and links Braun
and steinerd against the release's C library. The binaries and a read-only
UCM overlay live in the boot tail. The installed root stays unchanged.
Install Rust with the `aarch64-unknown-linux-gnu` standard library, readelf,
debugfs and simg2img. Allow room in `TMPDIR` for the expanded root image.

```sh
D=devices/lemonadep
for service in camera/braun sensors/steinerd; do
    cargo fetch --locked --manifest-path "services/$service/Cargo.toml" \
        --target aarch64-unknown-linux-gnu
done
n=111
release="$PERPETUA_BUILD/releases/devices-$n-lemonadep"
test -f "$release/manifest.json" || "$D/boot/build-release.sh" "$n"
"$D/boot/build-installed.sh" "$release" "$DENIAL_RELEASE" "$PERPETUA_BUILD/boot.img"
avbtool verify_image --image "$PERPETUA_BUILD/boot.img"
```

This path requires the artifact and module checksums from
`build-release.sh`. Use a fresh release number if a minimal manifest
already exists. Both builders refuse to replace an existing output file
and leave the phone untouched. The resulting 192 MiB image has a hash
footer without a vendor signature.

## On the phone

The tested setup already had the root on `denial` and slot B active.
Only `boot_b` was replaced. Keep a known-good slot and a separate copy of
the old boot image. A temporary RAM boot cannot check a replacement tail
because the system reads it from the partition. After boot, check
`uname -r`, `androidboot.slot_suffix=_b` in `/proc/cmdline` and the source
of `findmnt /usr/lib/modules`. Check the same values after a normal reboot.

Run `tools/test-boot-overlays.py` and `tools/test-release.py` from this
directory to test file permissions and release checks without a phone.
