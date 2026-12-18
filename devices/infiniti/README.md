# OnePlus 15 (infiniti)

The OnePlus 15 (CPH2747, project 24863), Kaanapali (SM8850), on
linux-perpetua (`devices/infiniti`). The kernel replaces the bootloader's
device tree with its own (FDT handoff).

boot-NAME.img holds the kernel and after it the tail: modules, the GPU,
Wi-Fi and Bluetooth firmware and boot/tail/. The ADSP, CDSP, modem and IPA
firmware come from the phone's own modem partition (`image/stock-firmware`).
The boot userspace is the init_boot every phone shares (`image/init-boot`).

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/infiniti`:
boot/ the built images; stock/ the stock `boot.img` of CPH2747_16.0.3.503(EX01),
the header template; firmware/tail/ the firmware the tail carries, laid out as
its firmware/, with `SHA256SUMS`:

| Tail file | From the phone's |
| --- | --- |
| `qcom/gen80200_sqe.fw`, `qcom/gen80200_gmu.bin`, `qcom/gen80200_aqe.fw` | GPU microcode, as linux-firmware names it |
| `qcom/kaanapali/OnePlus/Infiniti/gen80200_zap.mbn` | `vendor` (in super) `firmware/gen80200_zap.mbn`, signed for OnePlus |
| `qcom/kaanapali/oneplus/infiniti-vendor/vpu40_2v.mbn` | `vendor` (in super) `firmware/vpu40_2v.mbn`, the video codec's, signed for OnePlus: another phone's file of that name does not load here. The name is the one the device tree gives (linux-perpetua #121) |
| `ath12k/WCN7860/hw2.0/` | `modem` partition `image/peach/`, at the names ath12k asks for |
| `qca/brhbtfw20.tlv`, `qca/brhbtnv20.bin` | `bluetooth` partition: the Brahma patch and NVM the device tree names. The patch must be the `.tlv`: a patch named in the device tree is sent as TLV, and the `.mbn` beside it is an ELF |

## Packaging

`boot/build-boot.sh N [--name NAME]` builds kernel release N through
linux-perpetua-build unless it exists, and writes the vault's
boot/boot-NAME.img on the stock `boot.img` as header template.
`boot/tail/stock-firmware.conf` and `.sha256` name the stock firmware the
kernel was tested with.

## Booting

The phone runs the shared image from slot A, which stays the active slot:

```sh
fastboot flash boot_a boot-NAME.img
fastboot flash init_boot_a init_boot.img
fastboot reboot
```

The root goes on a `denial` partition of its own beside Android's
`userdata`. Back up `boot_a` and `init_boot_a` first: Android comes back by
writing them again, its data untouched. The bootloader, the other partitions
and the slot attributes stay stock; slot-success marks slot A once the boot
has proved itself. A kernel under test can still start from RAM with
`fastboot boot`.

## The tail

| File | What it does |
| --- | --- |
| `boot/tail/denial/outputs.conf` | the panel, 1272x2772 at 60 Hz: phonewave-system copies it to `/etc/denial/outputs.conf` where the phone has none |
| `boot/tail/phone.conf` `runtime-pm-auto=` | the DWC3 core and the QMP USB3/DP PHY forbid runtime PM by default: let them suspend while no cable is attached |
| `boot/tail/stock-firmware.conf`, `boot/tail/stock-firmware.sha256` | the ADSP, CDSP, modem and IPA firmware, signed for OnePlus, from the booted slot's `modem` partition, read-only; the kernel names it under `qcom/kaanapali/oneplus/infiniti` |
| `boot/tail/phone.conf` | turns on hexagonrpcd and the USB runtime PM; steinerd starts over D-Bus |
| `boot/tail/braun/imx709.toml`, `imx906.toml`, `ov50d40.toml`, `s5kjn5.toml` | braun's calibration files: each camera's role, zoom, focus travel and colour (see Camera) |

The display and the GPU are one DRM device (the kernel no longer passes
`msm.separate_gpu_kms`), so Denial picks the card and the render node by
itself.

The clock needs no rtc-offset service: the kernel keeps the RTC's offset in
PMK8850 SDAM2 at 0x7c, as on nx809j.

Wi-Fi is the WCN7860 on ath12k; Settings joins networks through the image's
NetworkManager.

Bluetooth is the WCN7860's other half, on hci_qca over SE18's UART. The
bootloader passes no Bluetooth address, so the controller comes up
unconfigured: radio-addr (services/radio/radio-addr), in every image, gives
it one from the SoC serial.

## Sensors

The sensors (lsm6dsv accelerometer and gyroscope, ak09919 magnetometer,
tcs3760 proximity and under-display colour sensor) sit on the ADSP.
hexagonrpcd and steinerd from `services/sensors` serve them;
`stock-sensors` finds the configuration in the erofs `vendor` and `odm` in
`super` and in `persist`. The core has no `ambient_light`: steinerd reads
the illuminance from `wise_rgb`, which reports only while the panel is on.
The sensor axes are the screen's, so the tail needs no `steinerd/top`.

## Camera

braun (services/camera/braun), in every image, finds the IMX906 main
camera, the OV50D40 ultrawide, the S5KJN5 telephoto and the IMX709 front
camera (linux-perpetua #121). The tail carries `braun/imx709.toml`,
`imx906.toml`, `ov50d40.toml` and `s5kjn5.toml`: each rear camera's role,
its zoom against the main camera (0.6x for the ultrawide's 16 mm, 3.5x for
the telephoto), as the stock camera app shows them, and each camera's
focus travel: the ultrawide's through its JD5516W and the front camera's
through a part reading back 0xEB, both of which the DW9719 driver takes,
the main camera's and the telephoto's through their DW9827C, which stock
drives as an AK7375. Colour is the stock tuning's, as chromatix-braun
(services/camera/braun/tools) reads it: the locus from OPlus AWB's
`awb_parameter` table, the matrices and lens shading from `com.qti.tuned`;
the tunings' own AWB reference points are Qualcomm's placeholders.
