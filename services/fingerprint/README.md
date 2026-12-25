# Fingerprint

Under-display fingerprint sensors that are only reachable through a signed
trusted app in the TEE: the Qualcomm TEE, or Trusty on the Pixel 6. One package serves every phone: the
`fingerprint-phonewave` recipe (`image/recipes/fingerprint-phonewave`) builds
libfprint with the uff driver, the helper the driver starts, a worker for
each sensor family and the contact children.

| Path | Hardware | Trusted app | Device |
|---|---|---|---|
| [`uff`](uff) | OPLUS UFF with a Goodix G7s optical sensor | `uff_gx` | `aston` |
| [`goodix`](goodix) | Goodix GUM5228 ultrasonic | `goodixfp64` | `nx809j` |
| [`goodix`](goodix) (`goodix-sz-ops.c`) | Goodix G3s optical (Motorola's "SZ" app) | `goodixfp64` | `rtwo` |
| [`jiiov`](jiiov) | JIIOV JV0307 optical | `ancapp64` | `roadstr` |
| [`g6`](g6) | Goodix G6 optical, in Trusty | `g6.app` | `oriole` |
| [`fpc`](fpc) | FPC1542 side capacitive, in Beanpod iSEE TEE | `7778c03f...ta` | `pissarro` |
| [`chipone`](chipone) | Chipone side capacitive | `fngap64`, a legacy QSEE app from the modem partition | `hawao` |

`uff/` also holds what every phone shares: the libfprint driver and its
patches, the helper, the presentation and touch contact clients, the
calibration import and fprintd's drop-in.

## How they fit together

- **libfprint driver** (`uff/libfprint/uff.c`): lets fprintd enroll, verify
  and store prints. It finds the sensor by its kernel driver and starts the
  helper.
- **Helper** (`uff/helper/`): reads the phone's `fingerprint/sensor.conf`,
  runs the worker it names and the contact child, and checks every message
  between them and the driver.
- **Worker** (`uff-worker`, `goodix-worker`, `goodix-sz-worker`, `jiiov-worker`, `g6-worker`):
  loads the vendor's signed trusted app unchanged through qcomtee and serves
  its file callbacks, or, for Trusty, opens the app that `trusty-apploader`
  loaded at boot. Calibration stays read-only. Where a resident session of the
  worker runs, its socket exists and a request goes to it.
- **Contact**: `presentation` asks Denial, through `denial-fingerprint-v1`,
  to light the sensor area while a finger is down, with the screen on or
  off; `touch` waits for the touchscreen to report a finger on the mark and
  lights nothing; `sensor` lets capacitive sensors (`fpc-worker`) detect
  finger contact directly through their own hardware IRQ with no display
  overlay.

A phone's boot image tail says what is its own: `fingerprint/sensor.conf`
(the sensor's id and name, worker, signed app, contact and calibration
files, and `Project=` where the trusted app wants the phone's project
name, passed to the worker as `--project=`), the signed app under `firmware/`, and Denial's
`denial/fingerprint.json` (the mark, and for an optical sensor the panel and
its lighting). On a phone whose tail names no sensor the driver finds no
device and nothing of this runs.

The kernel side belongs in linux-perpetua: `drivers/misc/oplus-uff-fp.c`
for aston, `drivers/misc/tee-fp.c` (`/dev/tee_fp`) for the Goodix and JIIOV
sensors, and `/dev/fp_illumination` in the panel drivers of the optical
phones (`Documentation/ABI/testing/dev-fp-illumination`).

## PIN and secure storage

A Qualcomm phone keeps the lock PIN in the Gatekeeper of the TEE's
keymaster64, and its trusted apps keep protected files. The package ships
the units (`goodix/system/`, named after the first phone that had them); a
phone turns them on with `gatekeeper=goodix` and `secure-storage=goodix` in
its tail's `phone.conf`, and fprintd then requires the storage
(`tail-units`). The 12R (Goodix) and the Edge 70 (JIIOV) do.

- `goodix-secure-storage` serves the trusted apps' protected files and RPMB
  callbacks. It keeps the files where stock does, under `data/` of `persist`,
  mounted at `/run/persist`, with the owner, mode and SELinux label
  of the file each replaces, so Android on the other slot still reads them,
  and commits the trusted apps'
  authenticated RPMB writes: the Gatekeeper PIN needs both. Factory
  calibration stays read-only, and nothing here programs an RPMB key.
  It owns QTEE's GPFS listener (0x7000) while it runs, so it also serves
  the sensors' own paths there: uff's `/denial-fingerprint/uff/` and
  JIIOV's calibration and template chunks, from the folders their workers
  use. Those workers then register only their other listeners
  (`goodix/shared-gpfs.h`).
- `qseecom-secure-storage` does the same over `/dev/qseecom_app` for phones
  whose keymaster64 uses legacy QSEECOM listeners (`secure-storage=qseecom`,
  `gatekeeper=qseecom`). On `hawao` it also serves the Chipone app's database
  (`chipone/chipone-gpfs.h`).
- `goodix-gatekeeper.socket` at `/run/gatekeeper/worker.sock`, one
  `goodix-gatekeeper-worker` per connection. Denial uses the native PIN
  wherever this socket exists. Its record keeps the opaque handle and SID,
  never the PIN. The phone has one PIN: the worker keeps its SID and
  handle in `/var/lib/goodix-gatekeeper`, refuses a second first
  enrollment and any other handle, and adopts a PIN enrolled before it
  kept one when that PIN first verifies. Only the current PIN changes it;
  root removing `enrollment` there allows a new one.
- The phone's user is in the `gatekeeper` group, which reaches the socket
  and may start Denial's PIN-gated fingerprint session for Settings
  (`/etc/sudoers.d/20-phone-fingerprint`).

A Trusty phone (oriole) keeps the PIN in Trusty's Gatekeeper the same way:
its tail's `gatekeeper=trusty` turns on `trusty-gatekeeper.socket`, at the same
`/run/gatekeeper/worker.sock`, and `trusty-gatekeeper-worker` keeps the
SID and handle in `/var/lib/trusty-gatekeeper`. Its tokens are signed with
the key `trusty-keymaster` agrees at boot (`services/trusty`).

A Beanpod iSEE phone (`pissarro`) boots Soter and serves its VFS and UFS
BSG RPMB relay (with RPMB key programming permanently refused) through
`beanpod-daemon`, keeps the PIN in Beanpod's Gatekeeper via
`beanpod-gatekeeper.socket` and `beanpod-gatekeeper-worker`, and holds the
FPC1542 TA session in `fpc-resident.service`.

The two workers are one program, [`gatekeeper/gatekeeper-worker.c`](gatekeeper):
the framing, the one-PIN rule and the kept enrollment, with a backend for its
TEE behind `gatekeeper/gatekeeper-backend.h`: `goodix/gatekeeper-qcomtee.c`
for Gatekeeper in the Qualcomm TEE's keymaster64, `gatekeeper/gatekeeper-trusty.c`
for Trusty's Gatekeeper app, after AOSP's trusty Gatekeeper HAL.

How `persist` is mounted is the mode. An owner who wants neither written
overrides the mount in `/etc/systemd/system/run-persist.mount.d/`
with `Options=ro,noload,nosuid,nodev,noexec`: secure storage then writes
only under `/var/lib/goodix-secure-storage`, and the phone can set no PIN.

## Adding a phone

A sensor family already here needs only the kernel side, the tail's
`sensor.conf` and `denial/fingerprint.json`, and the signed app. A new family
needs a worker for its trusted app, which the helper starts as
`<Worker>-worker`, and the kernel driver's entry in `uff.c`.

## Tests

Every build of the recipe runs the host tests of the wire formats
and the JIIOV and Chipone workers' file services under ASan and UBSan. The helper's
tests run with `cargo test` in `uff/helper/`, the Goodix ones with
`goodix/test_*.py`, the Gatekeeper worker's and its Trusty backend's with
`gatekeeper/test_gatekeeper.py` (the recipe runs those too). `uff/` names the tests that run on a phone.

## Licenses

Most of these files are not MIT. Source files say which license applies in
their SPDX header: the libfprint drivers and workers are LGPL-2.1-or-later,
like libfprint; code built against kernel UAPI headers is GPL-2.0-only. The
`libfprint/*.patch` series modifies libfprint and is LGPL-2.1-or-later. Files
without a header, such as the setup scripts and Python host tests, are MIT
like the rest of Phonewave.
