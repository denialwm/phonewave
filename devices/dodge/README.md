# OnePlus 13 (dodge)

OnePlus 13 (`PJZ110`, project `23821`, SoC SM8750 `"sun"`), active stock
firmware `PJZ110_16.0.7.201(CN01)` on slot B (`_b`). Targets the
`perpetua/v7.4` kernel branch in `linux-perpetua`.

Private inputs live in the vault, `${PHONEWAVE_VAULT:-device-vault}/dodge`:
`boot/` holds built boot images; `firmware/tail/` holds SHA256SUMS-pinned
blobs not redistributed in git; `stock/` holds the stock `boot_b-template.img`
and `SHA256SUMS`.

| Tail path under `firmware/tail/` | Stock source partition & path |
| --- | --- |
| `ath12k/WCN7860/hw2.0/*` | `modem` (`image/peach/`) / `vendor` |
| `qca/gng*` | `vendor` (`/vendor/bt_firmware/image/`) |
| `qcom/gen80000_{sqe.fw,gmu.bin,aqe.fw}` | `vendor` (`/vendor/firmware/`) |
| `qcom/sm8750/dodge/gen80000_zap.mbn` | `vendor` (`/vendor/firmware/`) |
| `qcom/sm8750/dodge/vpu35_4v.mbn` | `vendor` (`/vendor/firmware/`) |
| `qcom/sm8750/dodge/aw88461_acf.bin` | `vendor` (`/vendor/firmware/`) |

Packaging a kernel release N: `boot/build-boot.sh N [--name NAME]` packs the
`perpetua/v7.4` release and tail (including `OnePlus-13-tplg.bin` compiled
from `audio/topology/OnePlus-13.m4`) into `$PHONEWAVE_VAULT/dodge/boot/boot-NAME.img`
using `android-gki boot`.

## Partitions and ARB=1 safety

**`ARB=1` QFPROM fuse is blown on `dodge`.** Never touch, flash, erase, or
modify `xbl`, `abl`, `tz`, `aop`, `vbmeta`, `vbmeta_system`, `vbmeta_vendor`,
`dtbo`, `vendor_boot`, `persist`, `modemst1`, `modemst2`, `fsg`, GPT slot
attributes, or run `fastboot set_active`. Never wipe Android `userdata`
(`/dev/block/sda15`).

The `dodge` boot tail explicitly masks
`boot/tail/systemd/system/slot-success.service -> /dev/null` so nothing writes
GPT slot attributes on slot `_b`. `[boot]` is omitted from `device.toml` until
OTA updates are verified.

Stock partition layout on slot B (read-only reference):
- `boot_b -> sde48` (GKI v4, `100,663,296` B / `96 MiB`, `rollback_index = 0`)
- `init_boot_b -> sde65` (`8,388,608` B / `8 MiB`)
- `modem_b -> sde42` (`vfat`, `image/`, `Pakala.LA.1.0.r1-01218-STD.PROD-1`)
- `userdata -> sda15`

### Creating `sda16` (`denial`)

> **Warning (256 GB model only):** The hardcoded LBA/block numbers below and
> `devices/dodge/tools/gpt_tool_dodge.py` are **only** for the 256 GB OnePlus 13
> (`61,698,048` 4K blocks / `252,715,204,608` bytes on `/dev/block/sda`). Running
> these steps on a 512 GB, 1 TB, or any other storage variant will write a wrong
> partition table.

`sda16` (`PARTNAME=denial`) is **not** a stock OEM partition. It is created
beside Android's F2FS `userdata` (`sda15`) by shrinking `/data` and editing the
4K-LBA GPT on `/dev/block/sda` using `f2fs-resize` and
`devices/dodge/tools/gpt_tool_dodge.py`:

1. On rooted Android, read the phone's own `/dev/block/sda` size and sector size
   first:

   ```sh
   blockdev --getsize64 /dev/block/sda
   blockdev --getss /dev/block/sda
   ```

   **Stop immediately** if the output is not exactly `252715204608` bytes with
   `4096`-byte sectors (`61,698,048` blocks). Do not proceed on any other disk
   size.
2. Back up the primary (LBAs `0..5`, `24,576` B) and backup (LBAs
   `61698043..61698047`, `20,480` B) GPT regions from `/dev/block/sda`
   (rooted Android) and validate them with
   `python3 devices/dodge/tools/gpt_tool_dodge.py check`.
3. Build the 16-entry GPT on the host with
   `python3 devices/dodge/tools/gpt_tool_dodge.py build`, shrinking
   `userdata` (`sda15`, start LBA `4117956`) from end LBA `61698042`
   (`57,580,087` LBAs / `219.65 GiB`) to end LBA `55406079` (`51,288,124` LBAs
   / `195.65 GiB`) and adding `denial` (`sda16`, type GUID
   `0fc63daf-8483-4772-8e79-3d69d8477de4`) across LBAs `55406080..61698042`
   (`6,291,963` LBAs / `25,771,880,448` B / `24.00 GiB`). Verify the generated
   tables with `sfdisk --sector-size 4096 --verify` / `--dump` (and byte-level
   `cmp -l`), rather than relying on `sgdisk -v` against sparse 4K-LBA images.
4. On rooted Android, shrink mounted `/data` (`f2fs-resize /data 51283968`,
   which rounds up to `51,284,023` blocks, leaving `4,101` blocks / `16.02 MiB`
   margin below the new `sda15` boundary), verify the F2FS superblock, then
   **without rebooting** immediately write both primary and backup GPT regions
   with `conv=notrunc,fsync`, flush buffers, verify read-back SHA-256, and
   reboot.
5. Confirm `readlink -f /dev/block/by-name/denial` resolves to `/dev/block/sda16`
   (`25,771,880,448` B) and `/data` remains intact.

## Installing

The published shared Phonewave image (`denial-mobile-2026.12.20`,
`userdata.img`) was test-booted on `sda16` with the `dodge` boot tail
(`slot-success.service` confirmed `masked-runtime`, display and ALSA sound card
up; UCM awaits `#179`).

1. **Back up stock slot `_b` boot partitions** from rooted Android and record
   their SHA-256 hashes (exact sizes: `boot_b` `100,663,296` B, `init_boot_b`
   `8,388,608` B):

   ```sh
   dd if=/dev/block/by-name/boot_b of=/data/local/tmp/android-boot_b.img bs=1M
   dd if=/dev/block/by-name/init_boot_b of=/data/local/tmp/android-init_boot_b.img bs=1M
   sha256sum /data/local/tmp/android-boot_b.img /data/local/tmp/android-init_boot_b.img
   ```

2. **Prepare the rootfs on `sda16` (`denial`):** format/pack the Phonewave
   shared image as `ext4` with `encrypt,stable_inodes` (e.g.
   `mkfs.ext4 -b 4096 -i 8192 -O encrypt,stable_inodes`). Write it to
   `/dev/block/by-name/denial` from rooted Android (with `conv=fsync`, buffer
   flush, and read-back SHA-256 verification); `systemd-growfs-root` expands it
   to fill the `24 GiB` partition on first boot.
3. **Build the `dodge` boot image (kernel + EROFS tail) and shared
   `init_boot`:** `boot/build-boot.sh N [--name NAME]` packs the
   `perpetua/v7.4` kernel, modules, firmware, `OnePlus-13-tplg.bin`, and
   `boot/tail/` (including the `slot-success.service -> /dev/null` mask) into
   `$PHONEWAVE_VAULT/dodge/boot/boot-NAME.img` (`100,663,296` B). Build the
   shared boot userspace with `image/init-boot <out>/init_boot.img`
   (`8,388,608` B; pass the output path first).
4. **Install `init_boot_b` and `boot_b` on slot `_b`:** verify exact sizes and
   SHA-256 hashes of both images, then write **`init_boot_b` first** and
   verify read-back SHA-256 before writing **`boot_b` second** and verifying
   read-back SHA-256. From stock fastboot (`VolDown + Power`):

   ```sh
   fastboot flash init_boot_b init_boot.img
   fastboot flash boot_b boot-NAME.img
   fastboot reboot
   ```

   Never test `boot-NAME.img` alone via `fastboot boot` while stock Android
   `init_boot_b` is installed on UFS (GKI v4 pairs the RAM-booted kernel with
   UFS `init_boot_b`).

## Returning to Android

Restore the backed-up stock/rooted `init_boot_b` and `boot_b` images on slot
`_b`, **never** calling `fastboot set_active` or mutating GPT slot attributes
(`ARB=1` fuse is blown).

From stock fastboot (`VolDown + Power`):

```sh
fastboot flash init_boot_b android-init_boot_b.img
fastboot flash boot_b android-boot_b.img
fastboot reboot
```

## Stock firmware

The ADSP, CDSP, modem, and IPA firmware (and their device trees) are not
carried in the tail; `image/stock-firmware` mounts the booted slot's `modem`
partition (`vfat`, folder `image`) read-only and verifies `adsp.mdt`,
`adsp_dtb.mdt`, `cdsp.mdt`, `cdsp_dtb.mdt`, `modem.mdt`, `modem_dtb.mdt`, and
`ipa_fws.mdt` against `boot/tail/stock-firmware.sha256` (captured from
`PJZ110_16.0.7.201`, `modem_b -> sde42`, `Pakala.LA.1.0.r1-01218-STD.PROD-1`).

## Cellular and voice

`boot/tail/dmail/device.toml` configures `dmail` with `[data]` and `[ims]`
endpoints, and `boot/tail/systemd/system/dmail.service.d/10-wait-ipa.conf`
waits for IPA before starting `dmail`. `boot/tail/phone.conf` enables
`modem=dmail` and `audio-pd=adsp` (so `adsprpcd_audiopd` serves the voice
calibration).

Voice calls use `audio/voice.toml` (compiled into the tail by
`boot/build-boot.sh` via `services/audio/voicegen/voiceprofile.py`) and
`services/audio/ucm/ucm2/Qualcomm/sm8750/OnePlus-13/VoiceCall.conf`, which
exposes both `Earpiece` (`Receiver` at `1023`) and `Speakerphone` (capped at
`959`, `-6 dB` under stock tuning's `1023`).

## Audio

Sound card `OnePlus-13` with four FE PCM devices:
- `hw,0`: `MultiMedia1` playback -> `SECONDARY_MI2S_RX` (2x AW88461 stereo speakers/earpiece)
- `hw,1`: `MultiMedia2` capture <- `TX_CODEC_DMA_TX_3` (WCD9395 TX over `swr2`)
- `hw,2`: `MultiMedia3` playback -> `RX_CODEC_DMA_RX_0` (WCD9395 HPH, USB-C analog)
- `hw,3`: `MultiMedia4` playback -> `DISPLAY_PORT_RX_0` (USB-C DisplayPort AltMode)

The topology is built at packaging time from `audio/topology/OnePlus-13.m4`
using Phonewave's shared macros in `services/audio/topology`:

```sh
m4 -I services/audio/topology devices/dodge/audio/topology/OnePlus-13.m4 > OnePlus-13.conf
alsatplg -c OnePlus-13.conf -o OnePlus-13-tplg.bin
```

UCM2 (`services/audio/ucm/ucm2/Qualcomm/sm8750/OnePlus-13/HiFi.conf`) keeps
explicit `Device 1` on all four `SplitPCMDevice` capture blocks, caps
speakers at `959` (`-6 dB` under stock tuning's `1023`), runs Earpiece on
the `Receiver` profile at `1023`, and sets `Mic1` to `ADC1 Volume 10` with
`TX_DEC0/1 Volume 96`.

## Deferred items

- `boot/tail/denial/front-camera.json` is calibrated live on the `AA569`
  panel (`1440x3168`, `center_x=720`, `center_y=80`, `under_display`
  omitted).
- `boot/tail/braun/*.toml` (cameras), `boot/tail/keymint.conf` (disk
  encryption), and `device.toml` `[boot]` (OTA updates) are deferred until
  those subsystems are brought up and verified.
