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
| `boot/tail/dmail/device.toml` | the IPA data path for the modem (dmail); optional `[ims]` table names the stock build for VoLTE |
| `boot/tail/dmail/feature-map`, `boot/tail/systemd/system/oplus-feature-map.service` | writes the `oplusreserve1` `<Feature>` record to the kernel `project-info` feature map before dmail starts the modem |
| `boot/tail/phone.conf` | turns on dmail, hexagonrpcd and the USB runtime PM; steinerd starts over D-Bus |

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

## Modem

dmail (services/modem/dmail) owns the modem. The tail turns it on with
`phone.conf`'s `modem=dmail` and carries its device file,
`boot/tail/dmail/device.toml`. The data endpoints are those of Kaanapali's IPA
(AP to modem 2, modem to AP 24), as on the RedMagic 11 Pro and the 12R.
`modem-setup` starts rmtfs and tqftpserv on the phone's own `modemst1`,
`modemst2`, `fsg` and `fsc`, read-only; the kernel's `oneplus,project-info`
device gives rmtfs the board block the OnePlus modem reads.

The modem reads an XML `<Feature>` record from SMEM at start; the kernel's
`oplus-project` driver allocates the item but does not fill it, and without
it the modem comes up with no IMEI. `oplus-feature-map.service` runs before
`dmail.service`, and `dmail/feature-map` reads the record from the phone's
own `oplusreserve1` partition and writes it to
`/sys/devices/platform/project-info/feature_map`.

`[ims]` in `device.toml` names the target stock build for VoLTE; another
regional build overrides it in `/etc/dmail/device.toml`.

## Sensors

The sensors (lsm6dsv accelerometer and gyroscope, ak09919 magnetometer,
tcs3760 proximity and under-display colour sensor) sit on the ADSP.
hexagonrpcd and steinerd from `services/sensors` serve them;
`stock-sensors` finds the configuration in the erofs `vendor` and `odm` in
`super` and in `persist`. The core has no `ambient_light`: steinerd reads
the illuminance from `wise_rgb`, which reports only while the panel is on.
The sensor axes are the screen's, so the tail needs no `steinerd/top`.
