# phonewave-encryption

The key of the phone's encrypted folders, released by the lock PIN.

The person's folders, such as their home and Droidloom's Android data, are
encrypted with fscrypt: one v2 key, AES-256-XTS for contents and
AES-256-CTS for names, with the inode and block numbers as the IV so the UFS
inline crypto engine does the work where the root filesystem is mounted
`inlinecrypt`. The image's fstab mounts it so; an install made before
2026-12-19 needs `inlinecrypt` added to the root's options in its own
`/etc/fstab` before the key is first added, or the contents go through
`blk-crypto-fallback` in software until the next boot after the change.
The phone's own folders that keep the person's data go under the same key
(see "The phone's own folders"); the rest of the system stays plain, so the
phone boots and shows its lock screen before anyone types the PIN.

## How it works

It is on from the first start: the phone's setup (`first-user --encrypt`)
sets it up with the PIN chosen there, or with none, and moves the new
account's home and its Droidloom folder under the key while they hold only
what setup put there. Where the phone has TrustZone and it does not take the
key, `setup` makes nothing (status 3) and the phone's setup asks the person
whether to go on without encryption. Where it has none, or no driver for it,
`setup` makes nothing either (status 4) until the person agrees to the PIN
alone (`--without-trustzone`, or yes at a terminal): the phone's setup warns
and asks first.

`phonewave-encryption.service` runs as root from before the person's
session to shutdown. The key lives only sealed, in
`/var/lib/phonewave-encryption`: AES-256-GCM under an Argon2id hash of the
lock PIN (128 MiB, four passes), wrapped in a TrustZone KeyMint AES-256-GCM
key bound to Gatekeeper (`/run/phonewave-keymint/disk.sock` and
`/run/gatekeeper/worker.sock`) where the phone provides both. At boot the
folders stay encrypted and `/run/phonewave-encryption/locked` says so; Denial
and the session's services read it before they touch the home. The PIN
releases the key to the filesystem, the marker goes, and the service keeps
the key until shutdown, so a PIN set again with the account password seals it
anew. With the PIN off the key is sealed with the empty secret and unlocks at
boot by itself.

Where hardware Gatekeeper and KeyMint are active, wrong PINs are rejected and
throttled by TrustZone directly, and KeyMint requires a fresh Gatekeeper
Hardware Auth Token bound to each operation handle. A key sealed in TrustZone
stays there: when KeyMint is missing, a new PIN is refused rather than
sealing the key with the PIN alone.

A key sealed with the PIN alone, on a phone set up before its TrustZone
was on, moves into TrustZone at the next PIN unlock once Gatekeeper holds
that PIN, as Denial moves the PIN into Gatekeeper. The seal from before
stays as `state.pre-tee` until the PIN unlocks the key through TrustZone in
a later boot, then goes by itself.

On software-only phones, wrong PINs wait as Android's software Gatekeeper
makes them wait: 30 s after every fifth up to ten, after each one up to
thirty, then doubling every ten, up to a day. The count is kept on disk.

## Recovery key (optional)

Because a dual-booted Android or firmware update can wipe TrustZone Gatekeeper
or KeyMint state, `setup`, `reseal-tee`, and `recovery-key` offer an optional
48-digit recovery key (eight 6-digit groups, ~159 bits of entropy). It stores
an independent Argon2id + AES-256-GCM seal of the 64-byte fscrypt key in
`/var/lib/phonewave-encryption/state` without TrustZone. Move the recovery key
off the phone and never leave a copy on the phone. If TrustZone state is lost,
`phonewave-encryption recover` unlocks the folders with the 48-digit key so
they can be resealed under a fresh PIN.

## Before the PIN

Denial starts on its defaults and shows only the time and a PIN pad; the
PIN goes to this service, and Denial then reads the home and runs the whole
shell without restarting. The graphical session's services (Droidloom, the
portals, the calls manager, notifiers, the input method) start with the
session target, which Denial starts after the PIN, once the user manager
has reloaded and can see the person's own units; PipeWire's session manager
restarts then to read their volumes and devices.

A user service the login starts that reads the home waits the same way:

```ini
[Unit]
ConditionPathExists=!/run/phonewave-encryption/locked

[Install]
WantedBy=default.target graphical-session.target
```

On a phone installed before a unit gained the second `WantedBy`,
`systemctl --global reenable UNIT` once.

## The phone's own folders

Beside the home, the system keeps the person's data in folders of its own:
the journal, where Android's log goes too, the Wi-Fi networks and their
passwords, the Bluetooth pairings, the fingerprints' list and the messages.
They go under the key with the home. A package names its folders in
`/usr/lib/phonewave-encryption/folders.d/*.conf`, a folder a line, then the
units that keep their data in it:

```text
/var/lib/bluetooth bluetooth.service
```

The phone's setup moves them right after the home (`phonewave-encryption
protect`, which a person can also run by hand), and every unlock after a
start moves those still plain, such as a newer package's. A folder in use
outside a service waits for a later unlock.

Their services wait for the PIN: NetworkManager, BlueZ and fprintd carry
`ConditionPathExists=!/run/phonewave-encryption/locked` and start once
`phonewave-encryption-unlocked.path` sees `/run/phonewave-encryption/unlocked`,
which the service writes when the PIN releases the key. Its
`phonewave-encryption unlocked` moves what is still plain, starts each named
unit that is enabled, reloads the ones that already run, and has journald
flush this boot's lines from `/run` to the encrypted journal. The waiting
units are ordered after it, so one that something asks for on D-Bus right
after the PIN, as Denial's shell does NetworkManager, starts only once its
folder moved. So after a
restart the phone joins Wi-Fi only after the PIN; SSH over USB works all
along. dmail runs before the PIN, since calls and messages come then: it
seals what comes in and takes it into its store when reloaded (its
DESIGN.md, "Locked phone"). A boot that never sees the PIN keeps its journal
in `/run` only.

## The unlock socket

`/run/phonewave-encryption/unlock.sock`, for the `gatekeeper` group. One
request per connection: a 24-byte header, `PWEN1\0\0\0`, the op, the two
secrets' lengths and a zero, all `u32` little endian, then the secrets. The
reply is 24 bytes: `PWER1\0\0\0`, the status (0 or a negative errno), the
wait in ms, the flags (1 set up, 2 unlocked, 4 PIN on, 8 key held,
16 recovery key set, 32 TrustZone KeyMint, 64 TrustZone on this phone, set
up or not) and the
PIN's length, which the lock screen needs before it can read its own record.

| Op | Secrets | Does |
|---|---|---|
| 1, status | none | the flags |
| 2, unlock | the PIN | releases the key |
| 3, change | the current PIN, the new one | seals the key with the new PIN; an empty PIN is the PIN off |
| 4, reset | the caller's account password, the new PIN | seals the key with the new PIN, while the key is held; PAM's `login` stack checks the password |
| 5, setup | the first PIN | makes the key; root only, once; nothing where TrustZone does not take it |
| 6, recover | the 48-digit recovery key | unlocks without TrustZone |
| 7, reseal-tee | the PIN | reseals an existing key under TrustZone KeyMint, keeping `state.pre-tee`; root only |
| 8, set-recovery | the 48-digit recovery key (or empty to remove) | sets or removes the optional recovery seal while the key is held; root only |
| 9, check | none | whether the key could be sealed now as the next PIN would seal it: KeyMint makes and drops a key; Denial asks before Gatekeeper changes the PIN |

Statuses: `-EACCES` a wrong PIN or password, `-EAGAIN` wait, `-ENOENT` not
set up, `-ENODEV` TrustZone is needed and missing, `-EKEYREJECTED`
TrustZone did not take the first seal, `-ENOKEY` the key is not held for a
reset, `-EEXIST` already set up, `-EPERM` not root.

## Moving folders under the key

fscrypt encrypts only empty folders, so a folder with data moves:

```sh
phonewave-encryption setup                  # the PIN, twice
phonewave-encryption migrate /home/NAME /var/lib/droidloom/users
phonewave-encryption finish /home/NAME /var/lib/droidloom/users
```

`migrate` stops the services that use any of the folders, then for each
folder `D` copies it with `cp -a` into an encrypted `D.encrypting` beside
it, compares every entry of the copy with the original (type, mode, owner,
times, size, contents, link targets, extended attributes, hard links), swaps
the two in one `renameat2` and keeps the original as `D.plain`; the services
start again after the last folder. A run stopped anywhere
leaves `D` whole, and the next run picks up where it stopped. The service
that opened a login session with PAM, such as Denial's, stops with its
session; any other login in the folder, such as a shell over SSH, is not
stopped: close it first.
`finish` deletes `D.plain` and trims the freed blocks; `rollback` puts it
back and keeps the encrypted folder as `D.encrypted`.

The filesystem needs the ext4 features `encrypt` and `stable_inodes`
(`tune2fs -O encrypt,stable_inodes`, also on a mounted filesystem).

## Adding a phone

The key goes into TrustZone where two sockets exist:
`/run/gatekeeper/worker.sock`, the Gatekeeper that checks the PIN, and
`/run/phonewave-keymint/disk.sock`, the KeyMint that wraps the key. With
both, `status` sets flag 64 and `setup` seals in TrustZone; without them,
the phone's setup warns that the PIN alone protects the key. Bringing a
phone up is making both sockets appear.

### The kernel

linux-perpetua's shared configuration already has fscrypt and inline
encryption (`CONFIG_FS_ENCRYPTION` in `mobile.config`,
`CONFIG_BLK_INLINE_ENCRYPTION` and `CONFIG_SCSI_UFS_CRYPTO` in defconfig).
The device needs:

- The TEE's driver: `CONFIG_QCOMTEE` (`qcom.config`, `/dev/tee0`) on
  Qualcomm SM8550 and later, the Beanpod driver on MediaTek.
- The UFS inline crypto engine in its device tree. On Qualcomm the UFS
  node carries `qcom,ice` and the `qcom,inline-crypto-engine` node exists,
  as in `sm8550.dtsi`; MediaTek's `ufshcd-mtk` has it in the controller.
  Without it fscrypt still works, in software.
- `persist` and the UFS RPMB reachable, for the TEE's secure storage.

### The TEE

| TEE | `gatekeeper=` | `keymint=` | `keymint.conf` |
|---|---|---|---|
| QTEE, SM8550, SM8750, Eliza (`keymaster64`, numbered CBOR) | `goodix`, with `secure-storage=goodix` | `qcom-qti` | yes |
| QTEE, SM8850 (`keymaster64`, OneKeyMint) | `goodix`, with `secure-storage=goodix` | `qcom` | no |
| QSEECOM, SM8350, SM6225 (`keymaster64`, Keymaster 4) | `qseecom`, with `secure-storage=qseecom` | `qcom-qseecom` | yes |
| Beanpod iSEE (`tee=beanpod`) | `beanpod` | `beanpod` | yes |

A TEE with a Gatekeeper here but no disk KeyMint backend (Trusty, Trustonic)
needs one first: a client behind
`services/keymint/disk-keymint/keymint-backend.h`, its units and
`tail-units` lines, host tests and a selftest, as the ones there. It does
only what the backend header lists and refuses the rest, as `km-messages.c`
does: no `DeleteAllKeys`, no rollback-resistant or storage keys, no
`SetBootInfo`, and nothing that programs an RPMB key, so Android on the
other slot keeps its keys.

### The boot tail

The tail's `phone.conf` turns the units on, roadstr's for example:

```text
secure-storage=goodix
gatekeeper=goodix
keymint=qcom-qti
```

`qcom-qti`, `qcom-qseecom` and `beanpod` set the OS and patch levels at boot: the tail's
`keymint.conf` gives the ones stock Android sends (`os_version`,
`os_patchlevel`, `vendor_patchlevel`, `boot_patchlevel`), read from the
stock system and vbmeta; without it they come from
`/run/stock-firmware/vendor/build.prop`. `qcom` sends none and needs no
file. A fingerprint worker that registers QTEE's GPFS listener (0x7000)
itself leaves it to secure storage (`goodix/shared-gpfs.h`, as JIIOV's).

Pack the boot image, flash `boot_b` and boot. A phone's users get the tail
with the next published boot image.

### Checking it

```sh
/usr/lib/phonewave-keymint/qcom-qti-keymint-selftest   # or beanpod-, qcom-qseecom-, qcom-onekm-
phonewave-encryption status                            # flags include 64
```

The selftest must pass every check. It uses its own Gatekeeper test
identities, never the person's PIN.

### Turning it on

A phone installed from the image does it at its first start. On a phone
installed before, as root:

1. `tune2fs -O encrypt,stable_inodes` on the root's device, `inlinecrypt`
   in the root's options in `/etc/fstab`, and reboot.
2. Set the PIN again in Settings with the account password, so the
   hardware Gatekeeper enrolls it. A PIN enrolled before the socket existed
   is unknown to TrustZone, and `setup` then fails with "TrustZone did not
   take the key".
3. Back up the home and Droidloom's data, and check the free space:
   `migrate` keeps a whole second copy until `finish`.
4. `phonewave-encryption setup`, `migrate /home/NAME
   /var/lib/droidloom/users`, `protect`.
5. Restart, unlock with the PIN, check the folders, then `finish`.

`dmesg | grep fscrypt` then says `blk-crypto (native)` where the engine
does the work. Update the device's Storage row in `FEATURES.md`.

## Install

```sh
make check
make
sudo make install
```
