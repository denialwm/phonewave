# Nubia RedMagic 11 Pro (nx809j)

The phone dual-boots: Arch Linux on linux-perpetua from slot A, stock Android
(rooted) from slot B. Linux runs the image every phone shares (`image/`), on a
partition of its own named `denial`; Android keeps `userdata`. The kernel
replaces the bootloader's device tree with its own (FDT handoff). boot_a holds
the kernel and after it the tail: modules, the GPU, video, Wi-Fi, Bluetooth
and fingerprint firmware and boot/tail/. init_boot_a holds the init_boot every
phone shares (`image/init-boot`). Every other `_a` partition is a copy of its
`_b` one. `ssh nx809j` reaches Linux as root over USB at 10.77.71.2. Android
must stay on B: its dynamic partitions exist only for slot B in `super`.

The phone moved to the image on 2026-11-06. What the old root held and where
each piece went is in REMINDERS.md.

Private inputs live in the vault,
`${PHONEWAVE_VAULT:-/mnt/development/denial-os/device-vault}/nx809j`:
record.md, the add-device record; boot/ the built images and the devices231
boot image they take their header from; firmware/tail/ the firmware the tail
carries, laid out as its firmware/, except the Wi-Fi program (`amss.bin`,
`aux_ucode.bin`, `m3.bin`), which build-boot.sh takes from the Pad 4's
(`iceland/firmware/tail`); backups/ this unit's partition copies
(`backups/manifest.json`), the old root (nx809j-before-image-20261106) and
Android's storage (droidloom-20261109, a `phone-backup`), Denial's wallpaper
and appearance settings (denial-appearance-20261109, a tar of the files
under /home/logix); private-rootfs/ root's
authorized_keys, which init_boot also carries, the SSH host keys, the Wi-Fi
connection and sudoers; survey/ what was read from the phone.

Packaging a kernel release N: `boot/build-boot.sh N [--name NAME]` builds it
through linux-perpetua-build unless the release exists, and writes the vault's
boot/boot-NAME.img. The ADSP and modem firmware are not in the tail: they do
not fit beside the rest, and come from the phone's own modem partition
(`image/stock-firmware`), as on the 12R.

## Partitions

Only `boot_a` and `init_boot_a` are written, one at a time, and only from
Linux on slot A or its rescue. Never write vbmeta, dtbo, vendor_boot,
bootloader, firmware or calibration partitions. The rollback for each
partition is its stock copy in `backups/slot_b/`. Switching slots: see below.

Native credential storage has one exception, the package's default on
every Goodix phone: `goodix-secure-storage.service` updates encrypted secure
files under `persist/data` and relays trusted-app authenticated RPMB commits
(`services/fingerprint`). Factory calibration files remain read-only; RPMB key
programming and raw partition flashing remain forbidden. A fresh persist
backup is held privately, but RPMB monotonic state has no verified rollback.
The user accepted that limitation for native PIN/fingerprint bring-up.

The stock ABL answers `fastboot flash` and `fastboot boot` with "unknown
command", and fastbootd reports the device locked and refuses downloads.
Images are written with `dd` from the running system, or with fastboot from
the init_boot's rescue, which writes this slot's `boot` and `init_boot` and
the `denial` partition. Before each write, check that the running slot is
`_a`; read the partition back and compare hashes afterwards. A kernel that
resets the phone before SSH starts: hold a volume key from the boot logo
to stop in the rescue, then `fastboot flash boot boot-NNN.img` (a known-good
release from the vault) and `fastboot reboot`. If nothing boots, the
partitions are restored over EDL.

Packages writes the same two partitions for a user, through
`services/boot/phonewave-boot`: the running slot's `boot` or `init_boot`,
never `_b`, and only what the signed list offers for nx809j. Its
`device.toml` says `bootloader = false`, so Packages warns that a startup
which never runs needs EDL. The kept image (`/var/lib/phonewave-boot/previous/`)
goes back from Packages, from the rescue (Volume Up twice for the kernel,
Volume Down twice for the init_boot) or with `fastboot oem restore`.

## Switching slots

This bootloader's fastboot has no `set_active`, and it marks the active
slot twice in the partition table of the LUN that holds `boot_a` and
`boot_b`: by the slot attributes of every `_a`/`_b` entry, and by which
member of each pair carries which type GUID. The firmware finds `uefi`,
`abl`, `boot` and the rest by type. A table where the two disagree stops in
the bootloader's fastboot within seconds, and that fastboot can neither
switch nor write: only EDL reaches the table then.

qbootctl and `bootctl` move only the attributes and GUIDs of a fixed list of
about 20 partitions, with one retry. Do not use them here. Switch with
`tools/phone-slot-switch`, from Linux or from rooted Android:

```sh
tools/phone-slot-switch nx809j b --dry-run   # Linux, to Android
tools/phone-slot-switch nx809j b --reboot
tools/phone-slot-switch adb a --reboot       # Android, to Linux
```

It runs `phone-slot-check`, then moves every pair as Android's boot HAL
does: the target slot's members take the types they had when that slot
last booted, priority 3, 7 retries and the active bit; the other slot's
lose the active bit. It writes both copies of every table, reads them back,
and writes the old tables back when they differ. Each run saves the running
slot's table when it agrees with itself, so a phone switches only to a slot
it has run under the tool once. The XBL images (`xbl`, `xbl_config` and their
companions on LUNs 1 and 2) are chosen by the UFS boot LUN, which the tool
leaves alone; it refuses when they differ between the slots.

The first boot after a switch shows the boot logo twice: XBL still runs
from the old boot LUN, the bootloader sees the other slot active, moves the
boot LUN to it and resets. That reset costs one of the 7 tries; the second
boot starts the new slot. Once the slot is marked successful (Android does
it, and slot-success on Linux) the bootloader stops counting, and every
switch gives the target slot 7 tries again. Tested both ways on
2026-12-01: Linux on A to Android on B, and Android back to Linux.

If the target slot does not boot, the bootloader falls back by flipping
only the attributes, and stops in fastboot. Then, over EDL:

```sh
tools/phone-edl --loader DIR info                     # read only
tools/phone-edl --loader DIR slot a --reset           # the last layout slot A booted with
tools/phone-edl --loader DIR restore ~/.local/share/phonewave/slots/<GUID>/tables-a --reset
```

DIR is the signed EDL loader for this phone (Sahara image set and
`firehose-configure` with `Oem="ZTE"`); it is not shipped here. To enter EDL
(`fastboot oem edl` is refused): with the phone off, hold both volume keys
while plugging in the USB cable. The screen stays black and the host sees
`05c6:9008`.

## Installing

Android's f2fs `userdata` was shrunk online from rooted Android
(`F2FS_IOC_RESIZE_FS`) and the end of `sda` became sda13, GPT PARTUUID
`2225dabe-3937-4455-83a4-58a737b38f2f`; the vault keeps the partition tables
(`backups/gpt*`). It was named `linux` until the move, `denial` since, so
the image boots from it and leaves Android's data alone. Android still boots
from slot B's stock images; formatting `userdata` from Android is its own
recovery and leaves `denial` alone.

`image/build` builds the shared image; its `userdata.img` goes on
`denial`, where `flash.sh` puts it. With boot-NAME.img on boot_a and the shared
init_boot on init_boot_a, a phone whose `denial` holds no image stops in the
rescue (SSH at 10.77.71.2, fastboot), and from there:

```sh
fastboot flash denial userdata.img
fastboot reboot
```

Android's storage goes back with `phone-backup HOST --restore FILE` (or
`droidloomctl restore` on the phone).

## Video

Iris decodes H.264, HEVC, VP9 and AV1 (linux-perpetua 00c73d575034,
devices-393). It loads `qcom/kaanapali/nubia/nx809j-vendor/vpu40_2v.mbn`
from the tail: vendor's `firmware/vpu40_2v.mbn`, the one the vendor driver
picks on SoC revision 2. Nubia signs it, so another phone's file of that
name does not load here. To refresh it, read it from the booted slot's
`vendor` inside super, read-only, as `stock-sensors` does, into the vault's
`firmware/tail/`.

## Audio

The ADSP's audio graphs are the topology `qcom/kaanapali/Nubia-NX809J-tplg.bin`,
built from `audio/topology/Nubia-NX809J.m4` with Phonewave's AudioReach
macros (`services/audio/topology`). `boot/build-boot.sh` builds it so for
every boot image; the vault's copy is the shipped one:

```
m4 -I services/audio/topology devices/nx809j/audio/topology/Nubia-NX809J.m4 > Nubia-NX809J.conf
alsatplg -c Nubia-NX809J.conf -o Nubia-NX809J-tplg.bin
```

Without its DisplayPort lines it reproduces the vault's file byte for byte
(sha256 e38bd652...c2); they add the external display's graph,
DISPLAY_PORT_RX_0 behind a "DISPLAY_PORT_RX_0 Audio Mixer", on IDs the shipped
graphs do not use. The "undefined sink/source widget" messages name the back
ends' own widgets (Primary MI2S, the codec DMA ports, DisplayPort), which the
kernel adds. The UCM plays to the display only when the card has both the
mixer and "DP0 Jack", which the kernel's dp-dai-link brings (linux-perpetua
#85).

The speakers are two AW88461 amplifiers on PRIMARY_MI2S, set up from the
stock tuning (`qcom/kaanapali/nubia/nx809j/aw88461_acf.bin`). The UCM
profile is `kaanapali/Nubia-NX809J` in services/audio/ucm, and the image's
WirePlumber rule gives PipeWire software volume. The profile routes
MultiMedia1 to the speakers, keeps the ADSP stream gain at unity and sets
both amplifiers' `Playback Volume` to 959: 1023 is the stock tuning's level,
and each step of 64 is 6 dB. Stock protects the speakers in Android's audio
DSP, which has no counterpart here, so stay at or under 959. PipeWire sets
the volume in software.

Three analog microphones sit on the WCD939x: AMIC1 (stock's handset and
speakerphone mic, the default), AMIC4 (stock's game mic) and AMIC3. AMIC2
and AMIC5 have none. The profile records one at a time through ADC1 or ADC3
into MultiMedia3 at stock's ADC gain (12). The decimators add 20 dB (104;
84 is 0 dB): stock's level comes from ADSP calibration we do not run, and at
0 dB a room recorded about 19 dB quieter than with it. Capture needs
linux-perpetua 9ba37ef1db70 (devices-223).

Calls: the ADSP carries call speech between the modem and the hardware once
the kernel's q6apm voice session has started its two graphs, from the voice
profile `qcom/kaanapali/Nubia-NX809J-voice.bin`. boot/build-boot.sh makes it
with services/audio/voicegen from the stock ACDB, as `audio/voice.toml`
says: stock's handset path, the earpiece on PRIMARY_MI2S and the handset
mic (AMIC1) on TX_CODEC_DMA_TX_3. The earpiece is the left AW88461 (0x35)
on the firmware's Receiver tuning: the "Voice Call" verb's Earpiece device
sets `Left Profile` to Receiver and `Right Playback Switch` off, and HiFi's
Speaker device puts both amplifiers back on Music. These controls and the
earpiece voice profile came with devices-407; on older kernels the UCM
keeps the speaker call device. The verb puts Earpiece and Mic on the policy
PCM 13, and callaudio switches the card to it while dmail has a call. "Voice Call Volume" takes the ACDB's ten levels (9 loudest, the
default); "TX_AIF1 Capture Switch" mutes the microphone. The transmit graph
feeds AMIC1 and the earpiece's echo reference to Qualcomm Fluence.
It needs the ADSP FastRPC heap in devices-397 and the fastrpc-audio package's
audio-domain listener. Install the package before updating the boot image.
At call start the listener reads fluence_nn_module_fvxiv.so.1 and its
dependencies from the booted slot's read-only DSP partition.
While `Voice Call UCM Switch` is on, the kernel refuses the HiFi PCMs.
The card's controls are saved at shutdown and restored at boot, so a
switch saved on would leave PipeWire only the Voice Call profile: the
HiFi verb turns it off before anything else.

## Denial

The image's `denial` package and `denial.service`, as on every phone;
`pacman -Syu` takes a new release. Denial scales the panel by its pixel
density, 2 here.

## Always-on display

The RM692H5 cannot refresh slower than 60 Hz in normal mode, so its
driver's always-on blank uses the panel's idle mode instead of display-off:
the panel keeps showing its last frame from its own memory, at
`ambient_brightness` (stock 0x0120 = 288), while the display hardware is
off. The tail's `denial/ambient-display.json`, which the image copies to
`/etc/denial`, names the switch, the normal-mode
code whose picture looks like idle mode's (`brightness`, 400). Before DSI-1
goes dark the lock screen
keeps the time, the date, the wallpaper's subject and the fingerprint mark,
darkens the rest of the wallpaper and lets both fade into black below the
clock, while the backlight fades to that code. Denial sets the switch for
each always-on blank, lights the output once a minute for the clock while
the panel stays in idle mode, and clears it on wake, which leaves idle
mode at the backlight's level. The image lets the video group write it.
Kernels from devices166.

Idle mode keeps the rate the panel runs (144 Hz): at its 60 Hz timing the
always-on picture flickers faintly and each new picture tears across a
few lines for a moment, even with the host's mode at 60 Hz too. The
driver's `idle_low_rate` drops to 60 Hz anyway, for about 39 mW less; it
is off from the first kernel after devices545 (on by default before).

## Modem

dmail (services/modem/dmail) owns it, as on every phone: its `modem-setup`
starts rmtfs on the phone's own EFS partitions, read-only, and tqftpserv
(services/modem/linux-msm). The tail turns dmail on and carries its device
file, `boot/tail/dmail/device.toml`. The data endpoints are those of
Kaanapali's IPA (AP to modem 2, modem to AP 24), the same as the 12R. The
modem firmware comes from modem_b (`boot/tail/stock-firmware.conf`).

VoLTE: the `[ims]` section of the device file names the phone as the
stock Android on both slots does (REDMAGICOS11.5.8MR1_EA: Android 16, SDK 36,
build BQ2A.250705.001-BP2A.250605.031.A3), read from `system_a` and
`system_b` in super. The modem firmware comes from that build.

Leave a running modem alone: stopping it and starting it again resets the
phone, also with `echo stop` and `echo start` on its remoteproc. Seen again on
2026-12-30 (devices-692): 0.8 s after the second start the modem's watchdog
fires, then those of the CDSP and the ADSP, then the chip resets.

## Sensors

steinerd (services/sensors/steinerd) offers orientation, acceleration,
rotation rate, compass heading, light and proximity from the ADSP's sensor
core: lsm6dsv accelerometer and gyroscope, stk3a7x light and proximity,
ak0991x magnetometer, through the core's AKM rotation vector for the
compass. The ADSP reads its sensor
configuration from the host when it starts, so the tail turns on
`hexagonrpcd@adsp.service` (services/sensors/hexagonrpcd), which serves it from
the stock `vendor_b` and persist, copied at each start, read-only.
`steinerctl list accel proximity ambient_light` shows the three sensors.

## Camera

braun (services/camera/braun), in every image, finds the OV50E40 main
camera, the OV50D40 ultrawide, the OV02F10 auxiliary camera and the OV16A1Q
front camera, and develops the Camera app's photos. The tail carries
`braun/ov50e40.toml`, `ov50d40.toml`, `ov16a1q.toml` and `ov02f10.toml`: each
camera's role, the ultrawide's zoom against the main camera (0.5x, 120
against about 84 degrees across the diagonal), the main camera's focus
travel through its DW9785, and stock Chromatix colour calibrations (AWB locus,
5-CCT colour matrices, and 17x13 lens shading extracted from `vendor_b`
`com.zte.tuned.zte_*_qwjujube.bin`). Never run the DW9785's firmware download:
it rewrites the motor's eFlash.

## Battery stats

battery-stats (services/power/battery-stats), in every image, books the
battery per state, hour and build. The kernel release names the build: Denial is the
image's package.

## Fingerprint

The stock Goodix ultrasonic stack uses `goodixfp64`; the kernel provides
power, reset, IRQ and `/dev/tee_fp`. Native PIN setup, fingerprint
enrollment and lock-screen matching have succeeded. Preserve persist's
`goodix/` factory calibration and keep it read-only. Historical power-on
resets and the voltage correction are recorded in the private device vault.

fprintd runs on the `fingerprint-phonewave` packages, as on every phone
(services/fingerprint). The phone's part is in the boot tail:
`fingerprint/sensor.conf` names the sensor, the `goodix` worker, the touch
contact and the warm worker, and points at the signed app,
`firmware/goodix/goodixfp64.elf`, which
`services/fingerprint/goodix/build.py --assemble-only` assembles from the
stock `vendor_firmware_mnt`. `denial/fingerprint.json` places the mark. The
tail's `phone.conf` also turns on the Goodix PIN and secure storage units,
which fprintd then requires.

| Path | What |
|---|---|
| `/var/lib/phonewave-fingerprint/calibration` | This unit's calibration, copied once from persist's `goodix/` mounted read-only |
| `/var/lib/phonewave-fingerprint/templates` | The worker's private store |
| `/var/lib/goodix-secure-storage` | Secure storage's private data, and its overlay while persist is read-only |

The worker runs one-shot per operation (about 0.8 s for a list). For
verification it brings the sensor up and selects the templates while the
lock screen listens, screen on or off, and keeps it asleep until the touch.
After a rejected finger it stays up for the next attempt, up to 5 s, in
`/run/phonewave-fingerprint`. Contact is the touchscreen reporting one
finger held on stock's circle, centre (608, 2024) px, radius 120, also with
the panel off; nothing is drawn or lit. A finger lifted before the image is
captured fails the attempt; after it, the comparison goes on without it.

Both Settings apps enroll through deniald's PIN-gated fingerprint session.
The fingerprint marker uses the stock circle above.

The native PIN provider and secure storage are the package's
`goodix-gatekeeper.socket` and `goodix-secure-storage.service`
(services/fingerprint). The sensor worker delegates the shared listener so
Gatekeeper can verify an enrollment challenge while the sensor is active.
Secure storage writes where stock does, the package's default, with the
rollback limitation in Partitions; persist was saved to the vault again on
2026-11-06, before the first such write.

PIN and encryption: the tail's `keymint=qcom` turns on, beside Droidloom's
`qcom-keymint`, the disk-key KeyMint for this phone's OneKeyMint
(`qcom-onekm-keymint-setup.service`, `qcom-onekm-keymint-disk.socket`,
services/keymint/disk-keymint). It never sets the OS and patch levels, so
Android's Keystore keys keep the ones Droidloom gives. The home, Droidloom's
data and the phone's own folders are encrypted under the PIN's key
(services/encryption); the root needs `encrypt,stable_inodes` and mounts
`inlinecrypt`. Droidloom's data holds two large games here: before a
`migrate` of it, set their folders aside on the same filesystem and copy
them back after `finish`, since `migrate` keeps a whole plain copy.

The phone's fingerprint runtime uses native executables from the package.
The Python scripts in the development checkout assemble the signed app and
run tests; they are not part of the on-device unlock path. The bridge and worker
log unlock phase durations to fprintd's journal.
