# phonewave-boot

The phone's kernel and init_boot updates: Packages shows them in its
device section, the person decides if and when one is written, and the
phone goes back by itself when one does not start.

Kernel and init_boot updates never come through pacman. Writing a boot
partition is the one change a phone may not survive, and a bad one shows
only at the next start: it happens when the person asks for it, not as a
side effect of installing an app.

## The list

`image/publish` puts each phone's boot images on packages.denialwm.org
beside one list, `images/boot/index.json.asc`, clear-signed with Denial's
repository key (the key pacman trusts for Denial's packages, which
phonewave-system installs as `/usr/share/phonewave-system/denial-repo-key.asc`).
The list holds, for every phone, what its `devices/CODENAME/device.toml`
says under `[boot]` and its kernels, newest first, and the init_boot every
phone with an init_boot partition shares. Each release names its file, its
size and SHA-256 as written to the partition, and packed. The server keeps
five of each, so a phone can go back to an older one.

phonewave-boot checks the signature with gpgv against that key alone, not
pacman's keyring, which trusts more keys than Denial's. A list older than
the one the phone holds is refused, so an old copy cannot hide a release.

## What it does

| Command | What |
|---|---|
| `phonewave-boot status [--json]` | The phone, its slot and kernel, and per partition which release it holds, the newer one, what is kept to go back to and every release in the list |
| `phonewave-boot check [--json]` | Downloads the list, checks it, keeps it in `/var/lib/phonewave-boot`, and prints the status |
| `phonewave-boot flash boot\|init_boot RELEASE [--json]` | Writes a release of the list |
| `phonewave-boot restore boot\|init_boot [--json]` | Writes back what the last update replaced |
| `phonewave-boot accept [--wait]` | Keeps the update on trial |

Which release a partition holds comes from its hash: the first `size`
bytes of the partition against each release of the list. A kernel that is
none of them compares by the day it was built (`/proc/sys/kernel/version`)
with the newest release's; an init_boot by the day its
`/etc/init-boot-release` names, and one from before releases, which names
none, is older than every release.

What partition it is comes from the board: the codename is the first
compatible string's name (`motorola,roadstr`), as the early userspace takes
it, and the slot is `androidboot.slot_suffix` from bootconfig or the
command line. It writes only the running slot's `boot` or `init_boot`, and
only on a phone whose list entry says it writes them from the running
system (`running = true`).

A flash:

1. refuses while the last update is still on trial, and a phone whose
   bootloader alone writes its boot images;
2. downloads the image, checks the packed and unpacked size and hash
   against the list, and that it is a boot image (`ANDROID!`);
3. copies the whole partition to `previous/PART.img`, with its hash and
   release, and checks it read what the partition held;
4. puts the update on trial (`trial`);
5. moves the running kernel's boot image tail to memory (below), then writes
   the update, syncs, and reads it back from the storage. When it reads back
   different, the kept image goes straight back.

`--json` prints progress as lines of `{"stage": ..., "percent": ...}`,
stages `download`, `verify`, `save`, `write` and `check`; an error goes to
standard error, with status 1.

## The running system after a write

The early userspace mounts the tail of the running slot's boot image (the
kernel's modules, the phone's firmware and what services read about the
hardware, `image/README.md`) at `/usr/lib/modules` straight from the boot
partition. Writing that partition replaces those files under the running
system, which may run for days before the person restarts. Then fprintd,
which starts anew for every use, finds no sensor, Wi-Fi that loads its
firmware again after a sleep does not come back, and no module loads. Writing
the old image back does not bring the files back either.

So before every write, an update's or the kept image's, phonewave-boot copies
the running tail to a tmpfs and mounts it over
`/usr/lib/modules/RELEASE` (`src/tail.rs`). That costs its unpacked size in
memory, about 50 MiB, until the restart, which drops it.

- The stock firmware mounted inside the tail (`image/stock-firmware`) is
  bound into the copy, not copied.
- It covers the release folder, not `/usr/lib/modules`: a service that
  already runs with a bind of that folder, as fprintd does, gets the copy too.
- It happens only when the tail is mounted from the partition about to be
  written, so an init_boot copies nothing, nor does a second write in the
  same boot.
- When the copy fails, for want of memory or because the partition was
  written by hand and its tail is already gone, a line on standard error says
  so and the write goes on: it may be what repairs the phone.

It mounts in the namespace it runs in, so whatever starts it, as
denial-packages.service does, must not have a mount namespace of its own.
Writing a boot partition by hand (`dd`) has none of this: restart right after.

## The trial

The early userspace of every init_boot reads `trial` before it starts the
system and counts the start there. After three starts that never got Denial
running for a minute, the fourth writes `previous/PART.img` back (its
`boot-restore`, after checking its hash, and reading it back), moves `trial`
to `restored` and restarts. Packages then says the update was put back.

A release the phone put back is not offered again as the update: it stays
among the releases, installable by hand, and the next release is offered.

`phonewave-boot-accept.service` runs `accept --wait` at every start while an
update is on trial: once Denial has run a minute on a later boot than the
one that wrote it, the trial ends and the update stays. The kept image stays
too, for going back by hand: from Packages, `phonewave-boot restore`, or the
rescue (hold a volume key while the phone starts), where Volume Up pressed
twice within five seconds puts back the kept kernel and Volume Down twice
the kept init_boot, or `fastboot oem restore boot|init_boot` over USB.

What this cannot catch: a kernel that never reaches the early userspace,
and an init_boot whose early userspace does not run. Then only the
bootloader's fastboot brings the phone back (`fastboot flash boot` with a
known-good image), and where the bootloader refuses that, as the RedMagic's
does, EDL. Packages warns before such an update.

## Files

`/var/lib/phonewave-boot`:

| File | What |
|---|---|
| `index.json` | The last list whose signature checked out |
| `previous/PART.img` | What PART held before the last update: the whole partition |
| `previous/PART.sha256` | Its hash, as sha256sum writes it |
| `previous/PART.release` | Its release, empty when it was none of the list's |
| `trial` | The update on trial: `part`, `release`, `sha256`, `boot` (the boot that wrote it), `tries` |
| `restored` | The trial the early userspace ended by putting the kept image back |
| `staged/` | Downloads on their way |

`/run/phonewave-boot/init-boot` is the running init_boot's
`/etc/init-boot-release`, which the early userspace copies there: its
`id`, `date`, `version` and whether it lets the vault's keys in (`access`).

## Testing a list of one's own

`/etc/phonewave-boot.conf` takes `index=URL` and `key=FILE` lines, an
armored public key; without them the list is Denial's. A list for a test
phone, signed with a throwaway key and served from the workstation, which
a phone on USB reaches at `10.77.71.1`:

```sh
mkdir -m 700 test-key test-list
gpg --homedir test-key --batch --passphrase '' --quick-gen-key test ed25519 sign never
gpg --homedir test-key --armor --export test > test-key.asc
zstd -19 boot-578.img -o test-list/boot-578.img.zst
image/boot-list test-list/index.json --boot nx809j boot-578.img test-list/boot-578.img.zst
mkdir -p test-list/nx809j && mv test-list/boot-578.img.zst test-list/nx809j/
gpg --homedir test-key --clearsign test-list/index.json
python3 -m http.server -d test-list 8765
```

`image/boot-list` names each file as the server keeps it
(`CODENAME/NAME.img.zst`, `shared/init_boot-RELEASE.img.zst`), relative to
the list. On the phone, `/etc/phonewave-boot.conf`:

```
index=http://10.77.71.1:8765/index.json.asc
key=/etc/phonewave-boot-test.asc
```

with `test-key.asc` copied to that path. `phonewave-boot check` then reads
the test list; removing the file goes back to Denial's, whose signed time
must be newer than the test list's to be taken: remove
`/var/lib/phonewave-boot/index.json` with it.

## Building

`make`, `make check`, `make install`; the recipe is
`image/recipes/phonewave-boot`. The test of the tail's copy mounts in a user
namespace of its own, and says it was skipped where there are none.
