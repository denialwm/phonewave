# ASUS Zenbook A16 (`ux3607oa`)

The laptop runs Arch Linux ARM on `linux-perpetua` from its internal PCIe5 NVMe
drive, booted directly by UEFI (`systemd-boot`) with an EFI zboot kernel
(`vmlinuz.efi`), an external device tree (`ux3607oa.dtb`), and a Btrfs root
filesystem mounted without an initramfs.

Packaging a kernel release `N`: `boot/build-boot.sh N [--name NAME]` builds it
through `linux-perpetua-build` unless the release exists, and stages the UEFI
boot bundle into `$PHONEWAVE_VAULT/ux3607oa/boot/uefi-NAME/` (or `--out DIR`).
For local development against an object directory, pass `--objdir OBJDIR`.

## Partitions

Two GPT partitions on the internal NVMe drive:
- EFI System Partition (FAT32, mounted at `/boot`): holds `systemd-boot`
  (`EFI/BOOT/BOOTAA64.EFI`), `vmlinuz-ux3607oa`, `ux3607oa.dtb`, and
  `loader/entries/ux3607oa-*.conf`.
- Root partition (Btrfs, `compress=zstd:3`): holds the shared Phonewave root
  filesystem, the `ux3607oa` device overlay (`make install-device DEVICE=ux3607oa`),
  and `/usr/lib/modules/<release>/`.

## Installing

Build a bootable GPT disk image from the shared rootfs (`image/build`), the
staged UEFI boot bundle (`boot/build-boot.sh`), and the kernel's `modules-root`:

```sh
image/build-uefi ux3607oa /path/to/uefi-bundle /path/to/modules-root /path/to/root ux3607oa.img
```

Alternatively, copy the staged UEFI bundle onto an existing `/boot` (ESP),
install `/usr/lib/modules/<release>/` with `boot/tail/phone.conf` in it, run
`make install-device DEVICE=ux3607oa DESTDIR=/`, and install the `a16-ctl`
package. Every kernel release needs its own copy of `phone.conf`: it is what
starts the services of `a16-ctl`.

## Display

Samsung ATNA60YV04 2880x1800 @ 120 Hz OLED panel over eDP (`msm_dpu` +
`panel-samsung-atna33xc20`). `DRM_EFIDRM=y` holds scanout across early boot
while `DISPCC`/`GPUCC`/`DRM_MSM`/`ATNA33XC20` load as modules so
`clk_disable_unused()` does not gate live UEFI display clocks before `msm_dpu`
binds. External HDMI output is wired on `mdss_dp2`.

## Wi-Fi

Qualcomm WCN7850 / QCC2072 Wi-Fi 7 (`ath12k`) on PCIe4 (`0004:01:00.0`).
`90-zenbook-a16-power.rules` disables PCIe wakeup on the root port and endpoint
so `dw_pcie_suspend_noirq()` power-cycles `WL_EN` via `pci_pwrctrl` cleanly
across `s2idle` CX collapse.

## Bluetooth

Qualcomm WCN7850 Bluetooth over GENI UART (`hci_qca`) with runtime PM enabled.

## Audio

Qualcomm AudioReach (`q6apm`) with speaker amplification, 16 kHz VA DMIC
capture, and Low-Power Island wakeword gating (`lpi-gate`, board config in
`services/audio/lpi-gate/devices/asus,zenbook-a16-ux3607oa.conf`).
`adsprpcd_audiopd.service.d/ux3607oa.conf` points `ADSP_LIBRARY_PATH` at the
board's ADSP libraries and orders it after `graphical.target`.

## GPU

Adreno X2-85 (`freedreno` / Mesa `mesa-denial`) with the Perpetua devfreq
governor. `denial.service.d/ux3607oa.conf` pins compositor threads to the 12
Oryon prime cores (`cpu6-17`) and enables the desktop shell profile with
fractional XWayland scaling.

## Video

Qualcomm Iris hardware video decode/encode (VA-API / V4L2 M2M) plus `av1ecc_glymur`.

## Cameras

RGB (`ov02c10`) and IR (`hm1092` + `ir:flash`) cameras exposed through
libcamera / PipeWire.

## NPU

Hexagon v81 CDSP (`/dev/fastrpc-cdsp`, `cdsprpcd.service`) with 40-bit
`iommu-ranges` on `compute-cb@e`.

## Sensors

QSH ADSP sensor core (`adsprpcd_sensorspd.service` + `steinerd.service`),
providing Vishay VEML3328 RGBC/ALS/CCT light sensing for DenialWM automatic
brightness.

## USB4

Glymur USB4 host routers, legacy Port 0 (`15600000.usb4` + `pcie0`) and
USB4v2 80Gbps Port 1 (`15800000.usb4` + `pcie1`), via `qcom-usb4-host` with
Type-C DP, USB3, and PCIe/Thunderbolt tunnelling (`CONFIG_USB4=m`,
`CONFIG_USB4_QCOM=y`).

## Firmware Extraction (Cleanroom)

No proprietary firmware blobs are bundled in published images. From a live USB
(before overwriting Windows) or on an installed system, run:

```sh
sudo a16-ctl firmware extract           # auto-detects Windows NTFS read-only
sudo a16-ctl firmware status            # verify installed firmware
```

This copies the ADSP/CDSP/SOCCP/GPU/Video/Camera/ICC files from the user's own
Windows `DriverStore` (or extracted ASUS driver directory) and extracts both
`usb4-router-legacy.bin` and `usb4-router-v2.bin` from `QcUsb4Filter8480.sys`
into `/lib/firmware/qcom/glymur/ASUSTeK/UX3607OA/` (or `--dest DIR`).

## Power & Suspend

`s2idle` achieves full `aosd`/`cxsd`/`ddr` collapse (`smp2p_sleepstate`, SPEL
powercap, PMIC BCL hwmon, EC `platform_profile`). `90-zenbook-a16-power.rules`
disables redundant CPUCP DDR/LLCC devfreq polling and enables USB / Realtek
SD-card-reader runtime PM autosuspend.
