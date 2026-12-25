# Motorola edge (2021) (berlna)

Qualcomm SM7325 (Snapdragon 778G), 6.8-inch 1080x2460 Tianma NT36672E LCD
with DSC at 144 Hz, Novatek NT36675 touchscreen on SPI, Awinic AW8695
haptics, UFS storage. Tested on the XT2141-2 (US retail, `berlna_global`)
with Android 13 build T1RM33.1-110-17-8-2 on slot B; it is used as a daily
phone on Verizon (data, VoLTE calls, SMS, GNSS). The kernel half is in
linux-perpetua (devices: add Motorola edge 2021). FEATURES.md has the
details.

## Boot image

The bootloader takes an Android boot header version 3 image and has no
init_boot partition, so the early userspace rides in `boot` behind the
kernel. `boot/build-boot.sh RELEASE OUTPUT` packs a linux-perpetua release
for berlna with `image/boot-tail` and `image/init-boot --ramdisk`, and
writes it with linux-perpetua's `devices/boot/android-gki`, taking the
header and AVB footer from the phone's own boot image
(`$PHONEWAVE_VAULT/berlna/stock/boot.img`, checked by hash).

```sh
devices/berlna/boot/build-boot.sh RELEASE OUTPUT
fastboot flash boot_b OUTPUT
```

## Firmware

Nothing of the phone's is copied. At every start the early userspace binds
the stock firmware in from the phone's own partitions
(`boot/tail/stock-firmware.conf`). Motorola splits the fingerprint's trusted
app (`egtzappf`) into `.mdt` and `.bNN` pieces, so `boot/stock-firmware` is
`image/stock-firmware` with a join step: it assembles a split image from its
pieces, read-only, into the tail's firmware folder. The required files (ADSP,
WPSS, GPU zap, SQE, GMU, Novatek touch) must exist; other hashes only warn.
`stock-firmware.sha256` holds release T1RMS33.1-110-17-12's hashes. The
tested phone's slot B carries an older set (Android T1RM33.1-110-17-8-2,
MPSS ...441187.209): four ADSP, WPSS and zap files differ, the boot says
"stock firmware other than T1RMS33.1-110-17-12" and goes on, and all of it
works. `boot/tail/modem-firmware.sha256` is that tested modem set, which
the modem gate does require.

## Modem

dmail's `modem-setup` is replaced, through the `berlna-modem-gate` drop-in,
by `boot/tail/libexec/berlna-modem-setup`: Denial's Qualcomm path with every
prerequisite mandatory (rmtfs serving read-only, the booted slot's modem and
IPA firmware matching `modem-firmware.sha256`, the stock tqftpserv files,
tqftpserv serving), checked before it starts the modem: if any is missing
the modem stays off. A modem already running, after a dmail restart, is
left as it is. At power-off,
`berlna-stop-before-rmtfs` stops dmail before rmtfs and tqftpserv, which
saves about 8 s. Verizon needs these dmail fixes, in this pull request:
the IMS bearer on the profile that names the IMS APN, SMS over IMS where
the network has no CS domain (and IMS first while registered), and the
GNSS engine started from the last fix.

## Audio

`services/audio/ucm/ucm2/Qualcomm/sm7325/berlna/` has the HiFi and Voice
Call verbs (speaker, earpiece, microphone). The earpiece needs the WCD
SoundWire ports `HPHL Switch` and `CLSH PA Switch`. Two WirePlumber rules: a larger
headroom for the speaker (the ADSP takes the stream in bursts, and with the
default 10 ms periods the speaker stuttered), and the call sinks kept
running, because a mid-call route change prepares the new back end only for
a running front end.

## Session

The phone keeps the PIN in the TEE and has a fingerprint, so
`berlna-denial-session` starts Denial with `--start-locked` once a person's
account exists (not during setup). Wi-Fi power saving is off: on the
WCN6750 it adds 1-2 s of latency.
