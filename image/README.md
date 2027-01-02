# Device images

Working notes for installing a phone from images, without USB sessions to
partition, unpack and copy files by hand. Being tried on the Motorola Edge 70
(`roadstr`) first.

## What gets flashed

| Image | Built for | Holds |
|---|---|---|
| `boot.img` | one device | that device's perpetua kernel with its modules |
| `init_boot.img` | every phone | the early userspace (`image/init-boot`) |
| `ramdisk.lz4` | a phone with no `init_boot` partition | the same early userspace (`image/init-boot --ramdisk`), packed into `boot.img` after the kernel |
| `userdata.img` | one selection | the root filesystem: Arch Linux ARM, Denial, the services |
| `<codename>.img` | one UEFI device (`image/build-uefi`) | GPT disk image with FAT32 ESP (`systemd-boot`, `vmlinuz`, DTB) and Btrfs root with `make install-device` and kernel modules |
| `denialos-<arch>.img` | any UEFI PC (`image/build --generic` + `image/build-uefi --generic`) | GPT disk image for `x86_64` or `aarch64` with FAT32 ESP (`systemd-boot`, distro kernel + universal initramfs) and Btrfs root (`DenialOS`) |

Only the active slot's `boot` and `init_boot`, and `userdata` or `denial`. Never the
partition table, never an `_a` partition, never a slot command.

All through fastboot: the bootloader takes `boot` and `init_boot`, and the
root goes in from the init_boot's own fastboot, which takes `boot` and
`init_boot` too, on phones whose bootloader refuses to write them.

## Installing

The early userspace boots the first of the partitions `denial` and
`userdata` that holds a Phonewave root, which phonewave-system marks with
`/usr/lib/phonewave-system/root`. `denial` comes first: a user who made one
beside Android's `userdata` keeps Android's data. A phone fresh from Android
has no root on either, so it stops in rescue, and the rescue serves fastboot
(`fastboot/fastboot.c`). The screen, drawn on the framebuffer the bootloader
left lit, says why the phone stopped and what to run:

    fastboot flash userdata userdata.img
    fastboot flash denial denial.img

A pacman package goes in the same way, after the root:

    fastboot flash package droidloom-gapps-VERSION-aarch64.pkg.tar.zst

Google apps for Droidloom are that one package, published with every
Droidloom release in its repository; https://denialwm.github.io/droidloom/
links the current file. Its pkgrel is the release of the Android base it fits,
and the phone's `pacman -Syu` upgrades it from `[droidloom]` when that base
moves.

The fastboot stores it in the installed root
(`/var/lib/phonewave-system/flashed/`), and the phone installs it as it next
starts, before Denial (`phonewave-system/install-flashed`). Droidloom's first
setup turns on Google apps it finds installed, so the add-on flashed with
the image needs nothing else; `flash.sh PACKAGE...` does both. On a phone
whose Android has already booted the add-on installs but stays off: Google
apps cannot join existing Android data.

An SSH public key goes in the same way:

    fastboot flash ssh-key ~/.ssh/id_ed25519.pub

The fastboot appends it to `flashed/authorized_keys` in the installed root,
and `phonewave-system/flashed-keys` gives it to the phone's person as an
authorized key: as the phone next starts where it has an account, else when
setup makes one (`first-user`). It goes to
`/etc/ssh/authorized_keys.d/USER`, outside the home, which stays encrypted
until the lock PIN: SSH works on a phone still locked after a restart. An image without `--dev-access` holds no key,
so this is how its user gets SSH.

This fastboot writes only those two partitions and the `boot` and
`init_boot` of the slot the bootloader started (`androidboot.slot_suffix`,
never the other slot's), raw or sparse, and reboots;
`getvar denial-install` answers `yes` only here, which is how the flash
script knows the bootloader handed over. Every rescue serves it, whatever
stopped the boot, beside SSH at `10.77.71.2`. Over an earlier install the
phone boots that root instead. A volume key held down while the phone
starts, from the bootloader's logo until the install screen, stops it in
the rescue; `install-userdata` asks the installed system for it, which a
root holding `/etc/phone-rescue` gets once: the rescue removes the file, so
`fastboot reboot` starts the system again.

The rescue is also the way back from a kernel or init_boot update that
Packages wrote (`services/boot/phonewave-boot`): where the installed root
keeps the image an update replaced, its screen says so, and Volume Up
pressed twice within five seconds writes back the kept kernel, Volume Down
twice the kept init_boot, then the phone restarts. `fastboot oem restore
boot` or `fastboot oem restore init_boot` does the same over USB. Both run
the early userspace's `boot-restore`, which checks the kept image's hash
and reads the partition back. The rescue's SSH also lets in the installed
root's `/root/.ssh/authorized_keys`, so a published init_boot, which holds
no key of its own, still opens to whoever the phone lets in.

The early userspace counts the starts of an update on trial: after three
that never got Denial running a minute, it writes the kept image back
itself and restarts (phonewave-boot's README, "The trial"). Each init_boot
says which release it is in `/etc/init-boot-release` (`id`, `date`,
`version`, `access`), from the last commit under `initramfs/`, `fastboot/`
and `init-boot`; `-dirty` when those had uncommitted changes, which the
list never takes.

The init_boot is the same on every phone. The early userspace takes the
phone's codename from the device tree's first compatible, its name from the
model, and its USB addresses from the codename. `image/build` builds it into
each image; built with `--dev-access`, the rescue's SSH lets in root's keys
from every phone's vault, and without, nobody. The rescue draws its screen
only where the device tree describes the bootloader's framebuffer.

The early userspace starts the boot animation first
(`fastboot/boot-animation.c`): the logo, drawn on the framebuffer at the
screen's own size, the bootloader's and then the display driver's, with the
text console off it. It has a start, a loop that runs while the phone
starts, and an end to black, and it runs on after the switch to the
installed root. Denial's launcher, `denial-session`, asks for the end just
before Denial starts, through the FIFO `/run/boot-animation`, and waits
for it at most two seconds; the animation leaves once Denial holds the
display, and the console stays off until the next start. Two minutes without Denial play the end too and give the
console back; the rescue stops it at once, before drawing its own screen.

## The builder

You pick a distro (deferred: Arch Linux ARM only for now) and whether
Droidloom is in; the image is the same for every phone. The builder installs
exactly those packages into an empty root and packs the root and the shared
init_boot, plus a flash script. Each phone's boot image comes from its own
`devices/<codename>/boot/`.

Building chooses packages; it compiles nothing. Package install scripts and
pacman hooks are ARM programs, so the x86 build host runs them through QEMU.

Every file the image adds comes from a package, so `pacman -Syu` brings an
installed phone what a new image has. The phone's own system files are the
`phonewave-system` package (`recipes/phonewave-system`), whose files are
`rootfs/` at the paths they install to: `/usr/lib` where the program reads
it, so an override in `/etc` wins; `/etc` only where the program reads
nothing else, and there pacman keeps the user's edits. The build itself
writes only `fstab`, the partition layout, which every install owns.

The services every phone runs are listed in
`rootfs/usr/lib/systemd/system-preset/50-phonewave.preset`, and those of each
user's session, such as callaudio, in `user-preset/50-phonewave.preset`. When
a package first installs one, phonewave-system's pacman hook enables it, and
starts a system service on a running phone: the image's install turns them on, and so does the
update that brings a new one. Updates leave units alone after that, so what
the user turns off stays off. A device turns on the services its hardware
has from its boot image's tail ("The kernel's modules").

Phones update from three signed repositories at `packages.denialwm.org`:
`[denial]` (`arch/$arch`), Denial's releases, `[denial-phone]`
(`phone/$arch`), every package `recipes/` builds, and `[denial-featured]`
(the same folder), the recipes with `groups=(denial-featured)`: apps by other
makers, which Packages features (`featured/`) and which are not Denial's own
updates. Denial's
`tools/denial-builder phone-packages` builds `[denial-phone]` from Phonewave,
denial-apps and gpui `main` on the package builder, signs it with the
Denial key and publishes it. A recipe whose versions are all published
already is downloaded, not built. The image itself installs the packages
`image/pack` built here, so a test image needs no publish, and
`tools/phone-install HOST RECIPE...` puts a recipe's packages on a running
phone.

pacman.conf includes them from `/etc/pacman.d/denial.conf`, a
phonewave-system file, before Arch Linux ARM's repositories:
`usr/lib/phonewave-system/pacman-repos` puts the line there, from the image
build and, on a phone made earlier, from a pacman hook on the
phonewave-system update, which also drops the two sections the end of the
file had then (the old file stays as `pacman.conf.before-denial-first`).
pacman takes a package from the first repository that has its name, and
looks for replacements in that order too, so this order is what lets ours
take an Arch package's place.

The files a package carries for the desktop only stay off a phone: pacman
never unpacks what `/etc/pacman.d/phonewave-noextract.conf` lists, another
phonewave-system file, which pacman.conf includes from its `[options]` and
the image build reads too. `usr/lib/phonewave-system/pacman-noextract` puts
that line there the same two ways and removes a listed file that is already
on disk. On a phone made earlier the list of its day was a line in
pacman.conf: that line goes (entries the user added stay; the old file stays
as `pacman.conf.before-noextract-file`), and a file only the old list kept
out is unpacked from pacman's package cache.

A phone made from an image never needs a new image to keep up: it gets what
later images add through `phonewave-image`, which depends on the lists in
`packages/`.

### Replacing an Arch package

A package of ours that takes an Arch package's place (`ffmpeg-denial`,
`bluez-denial`) has its own name and says `provides=(NAME=VERSION)`,
`conflicts=(NAME)` and `replaces=(NAME)`, and goes in `packages/phonewave`.
`phonewave-image` then depends on Arch's name, which ours provides: a phone
that has Arch's package keeps a dependency that holds, and `pacman -Syu`
swaps it for ours through `replaces`, without asking anything that could
stop the update. A new image installs ours from the list. Ours follows
Arch's version of the package: when Arch moves on, rebuild ours, or what
needs the new version stops `pacman -Syu`.

## The kernel's modules

`boot.img` holds the kernel and, at the page after it (after the ramdisk,
on a phone with no `init_boot`), a read-only erofs
filesystem that `boot-tail` packs: the kernel's modules, every firmware file
the phone needs beyond its own partitions (the image carries no
linux-firmware: it serves phones of every vendor), `phone.conf`, which says
what the phone has, the units that belong to the kernel, such as
workarounds for its open issues, and what services read about the
hardware, such as dmail's `dmail/device.toml`. The bootloader loads only the kernel the
header lists. The early userspace mounts the rest in place, from the
partition, at `/usr/lib/modules` (`fsoffset=` the payload the header lists,
each part rounded up to a page, plus the header page: on a version 3 or 4
header that is the kernel and the ramdisk, on a version 2 header the
kernel, the ramdisk, the second stage, the recovery DTBO and the DTB),
points `firmware_class.path` at its `firmware/` and
hands its `systemd/system/` to systemd through `/run`. Nothing is copied;
the image holds an empty `/usr/lib/modules`.

`phone.conf` holds one `KEY=VALUE` a line, such as `modem=dmail` or
`sensors=adsp`. It names no unit: each package whose units only some phones
run says which units a line turns on, in
`/usr/lib/phonewave/tail-units/NAME` (its source's `tail-units`), and
phonewave-system's generator, `usr/lib/systemd/system-generators/phonewave-tail`,
links them at every boot before systemd loads its units. A rule may also
match a line of another tail file: the fingerprint session follows the
`Worker=` of `fingerprint/sensor.conf`. `KEY=*` matches any value, for a
program that reads its line itself: phonewave-system's `runtime-pm-auto=`
(platform devices allowed to suspend at runtime, such as a USB controller)
and `remoteproc-start=` (remote processors their driver leaves off).
`restart-after=REASON` is for the early userspace: when the bootloader's
`androidboot.bootreason` is exactly REASON, it restarts the phone before the
system starts. The Tab Pro needs it: started by a cable (`usb`), its
bootloader expects offline charging and does not load the radios' firmware.
Only name a reason that a restart replaces, or the phone never starts; a
held volume key still reaches the rescue. Unit names stay between packages,
which update together, and never reach a boot image; a phone without the
package starts nothing. `phonewave-tail --tail DIR --print` lists what a
tail turns on, and `image/tests/phonewave-tail` checks every device's;
`image/tests/phonewave-system-programs` checks the two programs. A tail's
`denial/outputs.conf` (the panel's mode) becomes the drop-in
`/etc/denial/outputs.conf.d/50-phonewave.conf`, copied again at each boot,
which Denial merges into the package's `/etc/denial/outputs.conf`.
Sleep stays off (`70-phone-sleep.conf` in phonewave-system) unless the
tail carries `systemd/sleep.conf.d/70-phone-sleep.conf`: tmpfiles copies it
to `/run` at boot, where it replaces the default, so the phone sleeps only
with a kernel that resumes reliably.

A package only some phones need stays out of `packages/` and goes in the
tail: the device's `tail-packages` names it, one name a line, and
`boot-tail` copies the newest file `image/pack` built for it into the
tail's `packages/`. At boot, phonewave-system's
`phonewave-tail-packages.service` installs the ones the phone does not
have yet, reloads systemd, and starts the units the tail turns on from
them, which systemd could not see when it planned the boot. From then
on they are packages like any other, and `pacman -Syu` keeps them current.

The kernel, its modules and their firmware are one partition write, so they
never disagree. Writing a new `boot.img` changes the files under the mounted
filesystem: reboot right after. Only `phonewave-boot` keeps the running
system whole until then: it moves the tail to memory before it writes
(`services/boot/phonewave-boot`, "The running system after a write").

## Firmware

Vendor firmware is not in the image. The kernel loads it from the phone's
stock partitions, read-only, where Android keeps it. Getting the stock
release onto the phone is the user's part; we name the release we tested.

A device whose kernel needs it records it in its boot tail
(`devices/<codename>/boot/tail/`):

- `stock-firmware.conf`: the tested release, the build ID the phone shows
  under About phone and in the name of the vendor's stock package; the
  partition that holds it, without the slot suffix; its filesystem and
  mount options; the folder in it; where the kernel looks for it, under the
  tail's `firmware/`; the files without which the phone cannot come up.
  A phone whose firmware lies in several partitions, or in logical ones
  inside `super`, gives a layout instead (`mounts`, `copies`, `firmware`,
  `files`; the comment at the top of `image/stock-firmware` says how), as
  the MediaTek phones do. `stock-firmware --lp-table SUPER NAME SLOT` prints
  a logical partition's device-mapper table, and `image/tests/stock-firmware-lp`
  checks that reader.
- `stock-firmware.sha256`: the hashes of that release's files. The signed
  headers (`.mdt`) carry the hashes of their segments, so a few small files
  pin the whole set.

`boot-tail` packs `stock-firmware` with them. The early userspace runs it
before systemd: it mounts the booted slot's partition and binds the folder
where the kernel looks, then compares:

- the tested release: it says so, and the phone boots.
- other firmware: it prints which release this kernel was tested with, and
  the phone boots.
- a required file missing, or no partition: it prints which stock release
  to flash, and the phone stays in rescue (SSH over USB).

The messages go to the boot console, on the screen and in the kernel log.

## First boot

Unattended, before Denial, from systemd's own tools where they exist:

- grow the filesystem to the whole partition (`x-systemd.growfs`)
- machine-id: the image ships `/etc/machine-id` empty
- SSH host keys and the pacman keyring, once, on the phone
- clock floor: `/usr/lib/clock-epoch` carries the image's build date

Nothing in the image belongs to one phone: no keys, no machine-id, no user.

Droidloom, in an image built with `--droidloom` or installed later from its
repository, is set up for the phone's user (the one `denial.service` runs
as) and starts with their session, as the Settings switch turns it on:
`phonewave-system`'s `droidloom-owner`, from a pacman hook when Droidloom is
installed and at boot until it is set up. Its setup reads the phone's GPU,
so it never runs inside the image build. Once set up it leaves Droidloom
alone, so Android the user turned off stays off.

## USB

Every phone is `10.77.71.2` on its cable and hands the computer `10.77.71.1`
by DHCP, so any computer reaches it with nothing to set up; SSH listens there
and on Wi-Fi. NetworkManager owns `usb0`. Its manual `phonewave-usb` profile
starts a private dnsmasq for DHCP without DNS, a router option or NAT.
The rescue is independent and always at `10.77.71.2`.

Several phones on one computer need a pair each. In the development vault's
`private-rootfs/etc/`, copy the packaged profile to
`NetworkManager/system-connections/phonewave-usb.nmconnection` (root, 0600),
keep its UUID, adjust the address and route, and match `phonewave/usb-dhcp.conf`
and `ssh/sshd_config.d/11-phone-usb.conf` to that subnet.

Upgrade over Wi-Fi and reboot to switch ownership. An existing
`/etc/systemd/network/10-phone-usb.network` keeps networkd in charge until
you migrate it and move it out of the way. Pudding keeps its own setup.
The preset does not disable an already enabled networkd: after checking
that no other links use it, disable it and its sockets for the next boot.
Do not run both DHCP servers on the same link.
Tools that write to a phone without checking its host key, such as
`install-userdata`, first read its device tree's model and stop on another
phone.

The phone routes through the computer when the computer shares its
connection (NetworkManager's "shared" mode, say), below Wi-Fi and mobile
data. Names resolve through systemd-resolved: NetworkManager gives it Wi-Fi's
servers and dmail the carrier's, and with the cable alone, where no
connection names one, its fallback servers answer.

## The first user

Setup is a mode of the shell: before a person's account exists, Denial shows
its setup instead of the lock screen. No "configured" flag.

- Without `--dev-access`, or with `--setup`, the image's `denial.service`
  drop-in runs Denial as the system account `denial-setup`
  (`sysusers.d/phonewave-setup.conf`, its home `/var/lib/denial-setup`) and
  names the helper in `DENIAL_FIRST_USER_HELPER`, which turns setup on.
- Setup asks the language, Wi-Fi, time zone, name and username, password,
  a lock PIN (skippable) and the phone's name. Wi-Fi joined there is saved
  for the whole phone.
- `phonewave-system/first-user`, through pkexec, makes the account in one
  step, password included, and refuses once a person's account exists. It
  sets the PIN as Settings does, the phone's name, time zone and language,
  and names the account in `denial.service.d/user.conf`.
- `first-user --zone TIME_ZONE`, as setup's time zone step ends, sets the
  zone and its country as the one the Wi-Fi radios follow, before setup's
  Wi-Fi step looks for networks.
- `first-user --encrypt` then encrypts the account's home and its
  Droidloom folder (`/var/lib/droidloom/users/UID`) with
  `phonewave-encryption`, its key sealed with that PIN, in TrustZone where
  the tail names it, or with none. The image's root has the ext4 features
  fscrypt needs; an older root gets them there. A failure leaves the folders
  plain (status 6 where TrustZone did not take the key, else 1), and setup
  asks whether to try again or go on without encryption. On a phone without
  TrustZone (status 8) setup warns that nothing keeps the key securely and
  asks first; agreed, `--encrypt --without-trustzone` seals it with the PIN
  alone.
- With a PIN, setup offers a recovery key (skippable): `first-user
  --recovery-key` makes it once and prints it, and setup shows it until the
  person goes on. Skipped, none is made.
- With a PIN and a fingerprint reader, setup then offers a fingerprint
  (skippable): `first-user --fingerprint` runs deniald's fingerprint session
  for the new account, opened by its PIN.
- `first-user --start` restarts Denial as the new account, on its home
  screen. Droidloom, where installed, is set up for it. An account left
  without `--start` (setup stopped halfway) starts the same way when setup
  runs again.
- The account joins `wheel`, `audio`, `input`, `render`, `video`, `dmail`,
  `gatekeeper` and (when `fastrpc` is installed) `fastrpc`, as `--dev-access`
  does for `logix`.
- `47-phone-setup.rules` lets `denial-setup`, at the phone, run the helper
  and change NetworkManager's connections; nothing else.
- `denial.service` is the phone session, the same on every device. It starts
  `denial-session`, which finds the screen's GPU; no device adds anything to
  it.
- The session logs in by itself, so it starts locked after a boot
  (`--start-locked`). When Denial starts again in the same boot it comes back
  locked or unlocked, as it was: it keeps that in `/run/denial`, which the
  service hands from setup to the new account. An encrypted home asks for its
  PIN once, for the home and the session together.
- SSH accepts keys only.

## Every phone

- Mesa main as `mesa-denial`, cross-built by `recipes/mesa-denial`: no Arch
  Linux ARM Mesa has the Adreno 722 yet. It provides and conflicts with Arch's
  Mesa packages, so no Arch Mesa replaces it, and only an image that lists it
  gets it. The recipe says how it retires once Arch's Mesa runs the phones.
  `recipes/mesa-denial/patches/` holds patches for GPUs main does not run
  right yet; the recipe applies only those it lists.
- No sleep: suspend and hibernation stay off until the kernels resume reliably.
- usb-sleep-inhibit holds a systemd-logind sleep inhibitor while a USB data
  host is enumerated (UDC configured or `usb0` carrier up) so s2idle does not
  disconnect USB or SSH; dumb wall chargers do not trigger it.
- slot-success marks the slot the system booted from successful once a boot
  has run a minute with Denial and SSH up, on whichever slot it was
  installed.
- hapticd finds a built-in vibrator by its bus; PipeWire adds a silent output
  while no sound card exists.
- radio-addr gives a built-in Wi-Fi radio and a Bluetooth controller the
  phone's own addresses, from the SoC serial, where the device tree gives
  none.
- accessory-pair pairs a stylus or keyboard that a dock driver reports
  (`ACCESSORY_BT_ADDRESS` uevents) without a prompt, and keeps a docked
  keyboard off Bluetooth so its keys arrive once.
- stylus-link passes an OPP stylus' handshake between a touch controller
  that has `pen_uplink` and the stylus over Bluetooth, and its pressure and
  barrel button into the pen input device. A device turns it on from its
  tail.
- Always-on display: a phone whose panel can hold a picture while off says
  how in its tail, `denial/ambient-display.json`, which phonewave-system
  copies to `/etc/denial` at boot; the panel driver's `ambient` switch is the
  video group's. Without the file Denial has no always-on display.
- Front camera: a phone with its camera in the screen says where in its tail,
  `denial/front-camera.json`, copied to `/etc/denial` at boot as well: the
  panel's size and the middle of the camera, in pixels from the top left of the
  upright phone, and `"under_display": true` where the camera is behind the
  pixels. Denial's island sits around it, and the clock is level with it. A
  camera in a corner needs its `"radius"` as well, so the clock starts after
  it. Take the numbers from the phone (the island's Position in Settings, which
  without the file counts from the line of the clock, 25 px times the scale) or
  from Android's `config_mainBuiltInDisplayCutout`. A camera in the frame needs
  no file.
- Round corners: a phone says how round its screen's top corners are in its
  tail, `denial/screen-corners.json`, copied to `/etc/denial` at boot too: the
  panel's width and the radius, in pixels. The clock and the battery stay clear
  of them. Android has the radius as `rounded_corner_radius`; one in dp counts
  times the density over 160. Without the file they are 20 px times the scale
  from the sides.
- Status bar: a phone whose front camera reaches below the usual bar says how
  tall the bar is in its tail, `denial/status-bar.json`, copied to `/etc/denial`
  at boot too: the panel's width and the height, in pixels from the top of the
  upright phone, a few below the camera. Apps begin under it. Without the file
  the bar is 48 px times the scale, and it is never less.
- Double tap to wake: a phone whose touch controller reports one says from
  which input device in its tail, `denial/wake-gestures.json`, copied to
  `/etc/denial` at boot too: the `Name=` in `/proc/bus/input/devices`. Settings
  then offers to turn it off. Without the file the double tap still wakes,
  always.
- Settings: a phone whose hardware needs other values than Denial's own says
  them in its tail, `denial/settings.json`, copied to
  `/etc/xdg/denial/settings.json` at boot: only the keys that differ, as they
  are in the user's file, without `version` and `revision`. What the user sets
  comes before them. The island's size around a larger camera is one
  (`plugins`, `denial_mix.island.size`); its position is not, since the
  camera's own file says that.
- Denial may turn Wi-Fi power save off while a screen is lit
  (`power_save_allowed`, the video group's).
- The msm driver keeps GPU buffers out of swap; a hung kernel reboots after
  10 s; core dumps are logged, not stored; wheel uses sudo; the phone's user
  is in the `dmail` group, and in `gatekeeper`, which reaches a hardware PIN
  provider and Denial's fingerprint session where the phone has one.
- The home screen starts with the clock and the image's apps
  (`rootfs/etc/skel/.config/denia-home/layout.json`).
- Denial may raise the Adreno's minimum clock while the user touches the
  screen (`70-phone-session.rules`).
- The lab tools in `../tools/` take the phone's SSH host.

## Trying it

Build, flash, look, change, rebuild. The loop has to be quick.

    image/build --droidloom --dev-access --setup
    /mnt/development/phonewave-cache/image/out/flash.sh   # phone in the rescue

To try the streams' heads on a phone that runs an image, with no hands on
it (about 7 minutes): `image/pack` brings every recipe to its commit, then

    image/build --droidloom --local-builds --dev-access --setup
    ssh HOST 'touch /etc/phone-rescue && sync && systemctl reboot'
    /mnt/development/phonewave-cache/image/out/flash.sh [PACKAGE...]

`--local-builds` installs the newest `tools/build` Denial and Droidloom
(with droidloom-gapps when that build packed it, in a `--dev-access` image
only) in place of the published releases. `flash.sh` waits for the rescue's
fastboot, writes the root and reboots; the phone starts in setup. It is the
install every user runs and needs nothing but fastboot: use it first. The
phone makes new SSH host keys, so forget the old ones
(`ssh-keygen -R HOST`).

`image/install-userdata [--microg] HOST [PACKAGE...]` does the same over SSH,
rescue included, and puts the old root's SSH host keys in the new one. It works
only while the rescue lets the workstation's key in; when it stops at
"no rescue shell", the phone already sits in the rescue: run `flash.sh`.

Either way the whole root is rewritten: copy off the phone first whatever
only it holds. To keep Android across an install:

    tools/phone-backup HOST DIR              # before: Android's storage to DIR
    out/flash.sh droidloom-gapps-...         # the image, with Google apps if the backup had them
    tools/phone-backup HOST --restore FILE   # after setup made the account

The restore runs once setup has made the account, which is when Droidloom
is set up, and takes root on the phone. It keeps the storage it replaces as
`DATA_DIR.before-restore-DATE` on the phone: delete it once the apps work.
On the phone itself the same is `droidloomctl backup FILE` and
`droidloomctl restore FILE` (Droidloom's docs/INSTALL.md).

To try what a new user gets, `image/build --droidloom --published` takes
every package from the published repositories and none that `image/pack`
built here; `--dev-access --setup` beside it keeps SSH for the lab.

## Generic UEFI images

In development: we publish no PC image yet.

`image/build --generic --arch x86_64|aarch64` builds a standalone DenialOS
rootfs for standard UEFI machines without phone-only packages (`phonewave-system`
is omitted; `packages/generic` lists the desktop/hardware set instead: distro
kernel + `mkinitcpio` universal initramfs, `linux-firmware`, Mesa + Vulkan,
PipeWire, NetworkManager, Bluetooth, `seatd`, `denial`, and `systemd-boot`).
`--generic` implies `--rootfs-only` and `--published`, writes to
`$PHONEWAVE_CACHE/image/out-generic-<arch>/root`, sets `/etc/hostname` to
`DenialOS`, and writes `/etc/os-release` with `ID=denialos` and `ID_LIKE=arch`.
Native `x86_64` builds run without QEMU; `aarch64` builds on an `x86_64` host
use `qemu-aarch64-static` as usual.

`image/build-uefi --generic` packs that rootfs into a bootable GPT raw disk
image (FAT32 ESP with `systemd-boot` `BOOTX64.EFI` or `BOOTAA64.EFI`, kernel,
and fallback initramfs + auto-sized Btrfs root with `x-systemd.growfs`),
re-entering a user namespace automatically when run unprivileged:

    image/build --generic --arch x86_64
    image/build-uefi --generic --arch x86_64 \
      /mnt/development/phonewave-cache/image/out-generic-x86_64/root \
      denialos-x86_64.img

The resulting image can be written directly to a disk or USB drive (`dd`) or
booted in a UEFI VM. Every UEFI image built by `image/build-uefi` (generic or
device) bundles `/usr/local/bin/denial-install` (`image/denial-install`), which
installs the running live USB system onto an internal disk (`sudo denial-install`
interactively, `--disk /dev/nvme0n1 --wipe` for a whole-disk install, or
`--root-part PART --esp-part PART` to dual-boot alongside an existing OS while
preserving its ESP). For UEFI devices with a custom `linux-perpetua` kernel
and DTB (such as `ux3607oa`), use `image/build --rootfs-only` with device-mode
`image/build-uefi DEVICE BOOT_BUNDLE MODULES_ROOT ROOTFS_DIR OUTPUT.img`
(see `devices/<codename>/README.md`).

## Publishing

Users install from `https://packages.denialwm.org/images/`, as the manual's
"Install on a phone" page says (denial-website,
`manual/content/docs/install-on-a-phone.md`, English and Chinese):

    image/build --droidloom --published              # GApps image, no --dev-access
    image/build --droidloom --microg --published     # microG image, into out-microg/
    image/publish denial-repo --both --note "One line on what changed" nx809j=/path/to/boot-321.img

`image/publish HOST [--boot-only] [--microg | --both] [--init-boot IMAGE]
[--note TEXT] [CODENAME=BOOT_IMAGE...]` packs `out/` as
`denial-mobile-DATE.zip` and/or `out-microg/` as
`denial-mobile-microg-DATE.zip`, and each boot image as
`boot/CODENAME/CODENAME-NAME.zip`, each with a `.sha256`, and uploads them;
it refuses an image or init_boot built with `--dev-access`. For a phone that
joins the image already published, `image/publish denial-repo --boot-only
CODENAME=BOOT_IMAGE` sends its boot image alone. The server keeps the two
newest images per variant.

Installed phones take kernels and init_boots from Packages, never from
pacman (`services/boot/phonewave-boot`). Each publish also puts every boot
image and the image's init_boot up compressed and adds them to the signed
list `boot/index.json.asc`: `image/boot-list` reads the kernel version and
build day from the image, and the init_boot's release from its
`/etc/init-boot-release`, and refuses an init_boot built from uncommitted
sources. The list is signed here with Denial's release key
(`denial/tools/denial-release-key sign-file`): `~/.config/denial-os/release-key`
names its encrypted archive (`archive=`) and recovery file (`recovery=`),
and the passphrase is asked once. The server's list is checked against
the repository key before anything is added, and goes up last. A new
init_boot alone, for every installed phone: `image/publish denial-repo
--boot-only --init-boot /mnt/development/phonewave-cache/image/out/init_boot.img`.
Each phone, and the init_boot, keep five releases; `--note` is the line
Packages shows beside each release it adds. A phone joins the list only
with a `[boot]` in its `devices/CODENAME/device.toml`: its partitions,
whether the running system writes them (`running`), and whether its
bootloader's fastboot does (`bootloader`). Test the image on a phone first, then publish that
same build. After publishing, bring the manual page up to date: the image's
name in its links and commands, and the device table's boot image and
tested stock firmware. A device joins the table when the published image
has passed on it. Google apps come from Droidloom's releases, not from here.

To try setup again on a phone that already runs the image, write nothing:
`tools/phone-setup-again HOST [PACKAGE...]` installs the given builds (say
`builds/<codename>/denial/latest/*.pkg.tar.zst`), removes the account setup
made with its fingers and Droidloom, and starts setup again in seconds
(`usr/lib/phonewave-system/setup-session`, which the image build runs too).
A new image is for changes to what the image holds.

One image for every phone: there is no per-device build. A phone's boot
image is its own (`../devices/<codename>/`); `flash.sh` writes only the root,
on `denial` where the phone has one, else on `userdata`, as the early
userspace boots it. For a quicker try on a phone that already runs an image,
`image/install-userdata HOST` writes the root the same way, over SSH from
the initramfs rescue, and keeps the phone's SSH host keys.

- `packages/base`: what every image gets. `rootfs/`: the `phonewave-system`
  package's files; `image/pack phonewave-system` rebuilds it.
- Output and caches live in `/mnt/development/phonewave-cache`
  (`PHONEWAVE_CACHE`), never in home; the image in `image/out/`.
- No root needed: the build runs in a user namespace, with the workstation's
  `/dev` and `/sys` out of reach of the install scripts. QEMU is
  `PHONEWAVE_QEMU`, else the workstation's `qemu-aarch64-static` (a static
  build, such as Fedora's `qemu-user-static-aarch64`), else Arch's
  `qemu-user-static`, downloaded and checked against Arch's keyring; Arch
  Linux ARM's keyring is trusted only through its pinned build key.
- The init_boot comes last, so `image/init-boot --check` runs first: the
  font in `PHONEWAVE_KERNEL`'s `lib/fonts`, the vault's
  `image/initramfs-bin/`, and a cross compiler that links static programs.
  A compiler with no C library of its own (Fedora's
  `aarch64-linux-gnu-gcc`) links against the `PHONEWAVE_SYSROOT` Arch Linux
  ARM root, as the recipes do.
- About two minutes once packages are cached. `--dev-access` puts in root's
  SSH keys from every phone's vault, the vault's `image/private-rootfs/`
  (the Wi-Fi network), the owner's wallpaper (`image/wallpaper/`) and the
  user `logix`; with `--setup` no account, and the phone's setup makes one.
  Such an image never leaves this workstation. A phone's own SSH host keys
  stay in its vault: the image makes new ones on first boot.

## Until Denial catches up

- `denial.service` sets `DENIAL_CPU_PLACEMENT=1`, `DENIAL_UI_CPU_MIN=512` and
  `DENIAL_RENDER_AHEAD=1`, the mobile shell's defaults in Denial's `dev`. They
  go once the denial package the image installs has them.
- `rootfs/etc/skel/.config/denial/settings.json` is the document a mobile
  deniald creates on first start, the mobile look included, with the owner's
  lock screen: wallpaper unblurred. It goes once the
  denial package the image installs seeds that look itself.
