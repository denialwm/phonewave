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

reference/stock-audio/ holds the stock `odm` partition's
`etc/acdbdata/acdb_cal.acdb`, from which the build makes the speaker
protection's configuration and the voice call profile, and dsp/adsp/ the
ADSP modules the speaker graph loads, with `SHA256SUMS`:
`libtfadsp_sb5_5_rx.so`, `libtfadsp_sb5_5_tx.so` (NXP's TFA DSP speaker
protection) and `nlc_bgth_v1_5.so` (OPLUS's post-processing), from `odm`'s
`lib/rfsa/adsp`.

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
| `boot/tail/denial/ambient-display.json` | the always-on display: the panel driver's `ambient` switch, and the backlight code Denial fades to before the panel takes its own always-on level |
| `boot/tail/denial/outputs.conf` | the panel, 1272x2772 at 120 Hz: phonewave-system refreshes `/etc/denial/outputs.conf.d/50-phonewave.conf` at boot |
| `boot/tail/phone.conf` `runtime-pm-auto=` | the DWC3 core and the QMP USB3/DP PHY forbid runtime PM by default: let them suspend while no cable is attached |
| `boot/tail/stock-firmware.conf`, `boot/tail/stock-firmware.sha256` | the ADSP, CDSP, modem and IPA firmware, signed for OnePlus, from the booted slot's `modem` partition, read-only; the kernel names it under `qcom/kaanapali/oneplus/infiniti` |
| `boot/tail/phone.conf` | turns on dmail, hexagonrpcd, the ADSP's audio domain (`audio-pd=adsp`) and the USB runtime PM; steinerd starts over D-Bus |
| `boot/tail/dmail/device.toml` | dmail's device file: Kaanapali's IPA data endpoints, the phone as its stock Android names it for VoLTE, and where it keeps the modem's feature map |
| `boot/tail/tfadsp-calibration.conf` | the speakers' factory resistance from persist for the speaker protection (services/audio/tfadsp-calibration) |

Always-on display: the AA601's driver keeps the panel powered through an
always-on blank and puts it in its low power always-on mode, which shows the
last frame from the panel's memory at a level of its own (`ambient_brightness`,
high or low) in its ultra low power state (`ambient_low_power`) while the
display hardware is off, through system suspend too. Denial sets the switch for
each always-on blank and clears it on wake. While the system is awake,
Denial updates the clock once a minute. During suspend the panel holds
the last frame. The image lets the video group write the switch.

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

## Audio

The card is `OnePlus-15` (UCM `kaanapali/OnePlus-15`). Two TFA9865
amplifiers on the primary MI2S, SD1, play the top speaker (left slot, also
the earpiece) and the bottom one (right slot). The ADSP runs stock's speaker
protection before them: NXP's TFA DSP RX module, OPLUS's post-processing
module, and the TX module, which takes the amplifiers' current and voltage
from SD0 in the same graph (`audio/topology/OnePlus-15.m4`,
services/audio/topology's `subgraph-device-i2s-tfadsp-playback.m4`). The
build takes the modules' configuration from the stock ACDB with
services/audio/voicegen's `acdbcal.py`; it carries the ACDB's nominal
speaker resistance, 7.4 ohm. tfadsp-calibration replaces it with the
phone's factory one from persist's `media/tfa_cali.bin` as the card comes;
the kernel sends it again whenever the speaker graph opens
(linux-perpetua, "ASoC: qcom: audioreach: keep the parameters a module
parameter control sets"; without that, the 7.4 ohm stay).

The microphones are the WCD9395's AMIC1 and AMIC5 on `TX_CODEC_DMA_TX_3`.
Calls run the voice profile `audio/voice.toml` makes
(services/audio/voicegen): the earpiece is the top amplifier in its receiver
mode, the speakerphone both, Fluence Endfire on both microphones.

## Sensors

The sensors (lsm6dsv accelerometer and gyroscope, ak09919 magnetometer,
tcs3760 proximity and under-display colour sensor) sit on the ADSP.
hexagonrpcd and steinerd from `services/sensors` serve them;
`stock-sensors` finds the configuration in the erofs `vendor` and `odm` in
`super` and in `persist`. The core has no `ambient_light`: steinerd reads
the illuminance from `wise_rgb`, which reports only while the panel is on.
The sensor axes are the screen's, so the tail needs no `steinerd/top`.

## Modem

dmail (`services/modem/dmail`) owns it, as on every phone: its `modem-setup`
waits for IPA, starts rmtfs on the phone's own EFS partitions, read-only, and
tqftpserv (`services/modem/linux-msm`), which serves the modem persist's
`rfs/msm/mpss`. The data endpoints are Kaanapali's IPA (AP to modem 2, modem
to AP 24), as on the 12R and the RedMagic 11 Pro. The `[ims]` section of the
device file names the phone as CPH2747_16.0.3.503(EX01) does (Android 16,
SDK 36, build BP2A.250605.015).

The modem reads a feature map from SMEM at start: the XML `<Feature>` record
`oplusreserve1` keeps 0x493000 bytes in (region, SIM configuration, IMEI SV,
the start of the SoC's serial). The kernel's project-info allocates the item
as stock Android's kernel does and gives it as `feature_map`; the device
file's `[modem.feature_map]` names the partition and offset, and
`modem-setup` writes the record there before it starts the modem. Without it
the modem starts with no IMEI. The partition is only read.
