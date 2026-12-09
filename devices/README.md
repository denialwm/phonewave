# Devices

One directory per device, named after the board in the kernel device tree
(`compatible = "oneplus,aston"` is `aston`).

```
<codename>/
├── device.toml   hardware facts
├── rootfs/       files installed on the device, at the same path
├── boot/         boot image packaging and init_boot sources
├── packaging/    pacman packages (aston)
├── tools/        host scripts: kernel install, reboot checks, Denial deployment
└── README.md     how to package and install for this device
```

`device.toml` records what the hardware is, not how it is configured. Keep it
to facts you can point to in the device tree, a driver, or the stock firmware.

`rootfs/` holds udev rules, systemd units, modprobe options and service
configuration for that device. Use the packaged locations (`/usr/lib/...`)
rather than `/etc`, which stays the administrator's.
The rootfs/ trees imported on 2026-10-20 mirror the devices byte for byte,
so many of their files still sit under `/etc`; they move to `/usr/lib`
when the device is next reinstalled from here.

A new device needs only `device.toml`. Add `rootfs/` when it has files to
install.

USB standby and connector-driver gaps are documented in [usb-standby.md](usb-standby.md).

## Boot images

`<codename>/boot/build-boot.sh N` packs kernel release N of
[linux-perpetua](https://github.com/denialwm/linux-perpetua) into the boot
image the device's README describes: the kernel, the early userspace
(`image/init-boot`) and the tail (`image/boot-tail`: modules, firmware and
`boot/tail/`). It reads three places, each with a default and a variable
that overrides it:

| Variable | What |
|---|---|
| `PERPETUA_BUILD` | Folder holding `releases/devices-N-<codename>/`, the kernel release |
| `PHONEWAVE_KERNEL` | The linux-perpetua checkout, for its `devices/boot/` tools and the rescue's font |
| `PHONEWAVE_VAULT` | Private inputs: `<codename>/` (template image, firmware with `SHA256SUMS`), `image/initramfs-bin/` (busybox, dropbearmulti) |

The device's README says which files its vault folder holds.

### A kernel release

`build-boot.sh` uses the release when its `manifest.json` exists and builds
it only when it is missing. A release folder,
`$PERPETUA_BUILD/releases/devices-N-<codename>/`, holds:

```
manifest.json                      {"release": "<kernel release>"}
artifacts/Image                    the kernel, device tree built in
artifacts/<codename>.dtb           the device tree
artifacts/kernel.config            the configuration
artifacts/System.map
modules-root/lib/modules/<kernel release>/
```

To make one from a linux-perpetua checkout on `perpetua/v7.3`, with the
kernel release named `<version>-devicesN-<codename>`:

```sh
D=barbet N=1 O=../build-$D
R=$PERPETUA_BUILD/releases/devices-$N-$D
ARCH=arm64 LLVM=1 devices/config $D $O
make ARCH=arm64 LLVM=1 O=$O LOCALVERSION=-devices$N-$D -j$(nproc) Image modules dtbs
devices/check $D $O
mkdir -p $R/artifacts
make ARCH=arm64 LLVM=1 O=$O LOCALVERSION=-devices$N-$D \
	INSTALL_MOD_PATH=$R/modules-root INSTALL_MOD_STRIP=1 modules_install
cp $O/arch/arm64/boot/Image $R/artifacts/Image
cp $O/arch/arm64/boot/dts/$(sed -n 's/^CONFIG_BUILTIN_DTB_NAME="\(.*\)"/\1/p' $O/.config).dtb $R/artifacts/$D.dtb
cp $O/.config $R/artifacts/kernel.config
cp $O/System.map $R/artifacts/System.map
printf '{"release": "%s"}\n' "$(cat $O/include/config/kernel.release)" > $R/manifest.json
```

Then, from this repository:

```sh
PERPETUA_BUILD=... PHONEWAVE_KERNEL=... PHONEWAVE_VAULT=... devices/$D/boot/build-boot.sh $N
```

It writes `$PHONEWAVE_VAULT/<codename>/boot/boot-N.img`. A release number
is used once: a changed kernel gets a new N.
