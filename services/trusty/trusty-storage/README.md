# trusty-storage

Secure storage and trusted-app loading for phones whose TEE is Trusty, the
secure OS Google's Tensor phones run beside Linux. Trusty keeps its own
storage, encrypted and authenticated, but it cannot reach a disk: Linux
carries its requests. Without that, Trusty's storage service does not start,
and neither does anything that needs it. A trusted app does not even load.

Two programs, after the Android Open Source Project's `storageproxyd` and
`trusty_apploader` (Apache License 2.0), whose protocols they follow:

- `trusty-storage` serves Trusty's storage requests: files in two
  directories, and the UFS RPMB.
- `trusty-apploader` loads signed trusted apps. Trusty checks the signature
  and its own policy; the loader only hands the package over.

The kernel side is linux-perpetua's Trusty driver (`drivers/trusty`), whose
IPC channel is `/dev/trusty-ipc-dev0`.

## What Trusty stores where

| Trusty file | Here | Filesystem |
|---|---|---|
| RPMB | `/dev/bsg/0:0:0:49476`, the UFS RPMB well-known LUN | `tp`: tamper proof |
| `0` | `/var/lib/trusty-storage/0` | `td`: tamper detecting, on the data partition |
| `persist/0` | `/run/persist/ss/0` | `tdp`: tamper detecting, kept across a reset |
| `alternate/0` | `/var/lib/trusty-storage/alternate/0` | `td` while Android runs a GSI; not used here |

Trusty keeps the superblocks of the file systems, and their counters, in
the RPMB. Android kept `td` on its own data partition, so installing Linux
erased it as a factory reset would: on the first start Trusty logs
`fs td: clear requested, create empty` and starts it over. `tdp` lives on
the phone's `persist` partition, which the device's boot tail mounts at
`/run/persist`, and stays as Android left it.

## What it lets through

`--write` is what the unit runs. Without it, `trusty-storage` is
read-only: RPMB counter and authenticated reads, file reads, and nothing
that changes a file or the RPMB, which is how to see what Trusty asks for
on a new phone.

In either mode:

- RPMB key programming is never sent. The key was programmed at the
  factory; programming it again is refused by the device at best and
  permanent at worst. Trusty asks for it when it cannot read the RPMB, for
  instance when nothing serves it, and its own policy refuses as well.
- Only RPMB request types the mode allows reach the device: counter and
  authenticated reads, and in `--write` authenticated writes and their
  result.
- File names are one plain component under the data directory, `persist/`
  or `alternate/`; nothing else is opened.

Every request is logged by command, file name and RPMB request type, never
by its data.

## Units

| Unit | Does |
|---|---|
| `trusty-storage.service` | starts when `/dev/trusty-ipc-dev0` appears (`70-trusty.rules`), ready once it serves Trusty |
| `trusty-apploader.service` | after it, loads every `*.app` in the tail's `firmware/trusty/` |

The order matters: an app load that reaches Trusty before its storage is
served never returns, and the loader port stays busy until a reboot.

A device turns the loader on with `tee=trusty` in its boot tail's
`phone.conf` (`packaging/tail-units`), and carries its signed apps under
`firmware/trusty/`; persist is phonewave-system's `run-persist.mount`.
Signed apps are the vendor's: they come from the vault, never from this
repository.

## Install

```sh
make check
sudo make install
```

`make check` runs the host tests of what is let through, under ASan and
UBSan.
