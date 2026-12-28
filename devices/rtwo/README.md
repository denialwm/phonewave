# Motorola Edge 40 Pro (rtwo)

The phone runs Arch Linux on linux-perpetua from slot B. Slot A keeps stock
Android, and the bootloader falls back to it while slot B is not marked
successful. boot_b holds the kernel with its device tree built in, and after
it the tail; init_boot_b the init_boot every phone shares (`image/init-boot`).
The root is the image every phone shares (`image/`), on `denial` where the
phone has one, else on `userdata`. The ADSP, CDSP, modem, IPA, GPU zap shader
and video firmware come from the phone's own `modem_b`
(`image/stock-firmware`). The image has no linux-firmware: the tail
carries the GPU microcode (modem_b's, at the name the kernel asks for) and
linux-firmware's generic WCN7850 Wi-Fi and Bluetooth files. A WCN7850 whose
board id is not programmed (255) matches no entry of the generic
board-2.bin; the packer adds one with the data of Qualcomm's reference board
270, as the 12R's file has. Motorola's own board data (modem_b's
`kiwi/bdwlan.elf.rtwo.*`) crashes linux-firmware's `amss.bin` while it loads.
`ssh rtwo` reaches the phone as root over USB at 10.77.71.2.

The phone has no `denial` partition: the image goes on `userdata`, which
is Android's data. Writing it erases Android's data; Android on slot A then
starts as if new.

Private inputs live in the vault, `${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/rtwo`:
stock/boot.img, boot_b as shipped (W1TRS36H.56-13-1-4), the boot header and
AVB template; firmware/tail/ the tail's firmware with its SHA256SUMS (README.txt there
says where each file comes from); reference/stock-audio-b/ stock's audio
calibration, `vendor/etc/acdbdata/kalama_mtp` out of vendor_b; backups/ the modem
EFS (fsg, modemst1, modemst2, fsc) and super's first blocks.

## Packing

`boot/build-boot.sh RELEASE OUTPUT` packs a linux-perpetua-build release for
rtwo into a boot image: the kernel, then its modules, the speakers' audio
topology (`audio/topology/Motorola-Edge40Pro.m4`, at
`qcom/sm8550/Motorola-Edge40Pro-tplg.bin`) and voice call profile (`audio/voice.toml`,
below), the vault's firmware and `boot/tail/`, as the
filesystem `image/boot-tail` packs. The stock boot.img is checked against its
sha256 before anything is built. `boot/tail/stock-firmware.conf` and `.sha256`
name the stock firmware the kernel was tested with; the tail turns on
hexagonrpcd (the ADSP's sensors) and dmail, with the modem's data path and
IMS identity in `dmail/device.toml`.

## Installing

From the bootloader (Volume Down and Power from off), unlocked:

    fastboot --set-active=b
    fastboot flash boot_b boot.img
    fastboot flash init_boot_b init_boot.img
    fastboot reboot

A phone with no Phonewave root on `userdata` stops in the shared rescue,
whose fastboot takes the root:

    fastboot flash userdata userdata.img

or the image's `flash.sh`, which waits for that screen, writes the root and
reboots. On a phone that
already runs the image, `image/install-userdata rtwo` rewrites the root and
a new boot image goes to `/dev/disk/by-partlabel/boot_b`; compare its sha256
before rebooting.

## Calls

The ADSP carries call speech between the modem and the hardware once the
kernel's q6apm voice session has started its two graphs, from the voice
profile `qcom/sm8550/Motorola-Edge40Pro-voice.bin`. boot/build-boot.sh makes
it with services/audio/voicegen from the stock ACDB, as `audio/voice.toml`
says: stock's handset path, the earpiece on WSA_CODEC_DMA_RX_0 and the
handset mic (AMIC1) on TX_CODEC_DMA_TX_3. Both channels of the port carry the
call, and the "Voice Call" verb picks who plays it: its Earpiece device the
top amplifier alone, its Speaker device both. "Voice Call Volume" takes the
ACDB's eight levels (7 loudest, the default); "TX_AIF1 Capture Switch" mutes
the microphone.

Stock's transmit graph has Qualcomm's Fluence, which the ADSP loads when a
call starts: fluence_ef_module_fvxii.so.1, from the booted slot's read-only
DSP partition through fastrpc-audio's listener (`audio-pd=adsp` in the tail's
phone.conf), into the heap that the device tree gives the ADSP
(`adsp-rpc-remote-heap`).

While `Voice Call UCM Switch` is on, the kernel refuses the HiFi PCMs, and a
call that is cut short leaves the amplifiers' digital volumes at 0. The card's
controls are saved at shutdown and restored at boot, so the HiFi verb turns the
switch off and sets the volumes before anything else.

## Cameras

braun (services/camera/braun), in every image, finds all four and develops
the Camera app's photos: the OV50A40 main camera (4096x3072), the S5KJN1
ultrawide (4080x3072), the IMX663 telephoto (4032x3024) and the OV60A40 front
camera (4576x3296), at 30 fps. All but the telephoto bin 2x2; there are no
full-resolution modes, and no OIS.

The tail's `braun/` has each camera's role and zoom, the focus travel, and
the white points, colour matrices and lens shading of the module's stock
tuning. The three focus motors end short of their code range: the travel is
what the factory measured on one phone's modules (their EEPROMs, at 0x50 on
each camera's bus), with some room for others. The IMX663's driver leaves out
stock's flip, so its picture and its shading map are half a turn from stock's.

## Suspend

`s2idle`, allowed by `boot/tail/systemd/sleep.conf.d/`. The PMICs run the
shared supplies in automatic mode, the ADSP holds the Wi-Fi link, and SMP2P
tells it when the phone sleeps: DDR, CX and XO all collapse. What still holds
them up is outside Linux: a modem that searches for a network, and for XO the
Bluetooth controller while it is on.

## Recovery

- Linux does not start: slot B is not marked successful until it is, so
  after the bootloader's tries run out it starts Android on slot A. To try
  slot B again, `fastboot --set-active=b` from the bootloader. Never set the
  slot from Linux. With the root on `userdata`, Android on slot A cannot
  mount its data there and asks, from its recovery, to wipe it: decline,
  or the Linux root goes with it.
- The kernel starts but the root does not: the shared rescue serves fastboot
  and SSH at 10.77.71.2. A volume key held from the bootloader's logo until
  the install screen stops there on purpose.
- Back to stock: `fastboot flash boot_b` and `init_boot_b` with the stock
  images of the release on slot B, or `fastboot --set-active=a`.

## Never write

- Anything `_a`: slot A is Android's and the bootloader's way back.
- The partition table, on any LUN. A bad table on this phone needs EDL and a
  firehose loader to undo.
- `super`, `vbmeta*`, `dtbo_b`, `vendor_boot_b`, `recovery_b`, `modem_b`,
  `dsp_b`, `bluetooth_b`, `logo_b`, and the boot chain (`xbl*`, `abl*`,
  `tz*`, `hyp*`, `aop*`, `uefi*`, `devcfg*`, `keymaster*`, `cpucp*`,
  `qupfw*`, `storsec*`, `uefisecapp*`, `spss*`, `prov*`).
- `fsg_*`, `modemst1`, `modemst2`, `fsc` (the modem's EFS: IMEI and
  calibration) and `persist` (the sensors' calibration). The vault keeps a
  copy of the EFS.

Linux writes `boot_b`, `init_boot_b` and `userdata` (or `denial`), nothing
else.

## Facts read from the phone (2026-12-02)

- Board id 0x241/0xb1b0, stock W1TRS36H.56-13-1-5 on A, -1-4 on B.
- Kernel 5.15.189-android13-8; Virtual A/B.
- Panel: CSOT AMOLED, Novatek NT37705, 1080x2400, DSC 1.1 (10 bpc, 8 bpp,
  540x12 slices), command mode; reset GPIO 133, TE GPIO 86; vddio L12B,
  dvdd L11B, vci L13B. Driver: panel-novatek-nt37705 ("csot,nt37705-v1"),
  48, 60, 90, 120 (preferred) and 165 Hz; the rates differ only in 0x2f and
  page 8's 0xe0.
- Touch: Goodix GT9916 on spi4; reset GPIO 24, IRQ GPIO 25; avdd L9B,
  vddio L10B.
- Keys: Volume Up on PM8550 GPIO 6, Volume Down on PMK8550 resin.
- Wi-Fi/BT: WCN7850 family on pcie0 and uart14; enables GPIO 80/81.
- The modem partition is ext4 (not vfat) and carries the GPU zap shader,
  SQE and GMU firmware and the video firmware besides the DSPs'.
- USB: SuperSpeed and DisplayPort go through a PS5169 redriver.
