# Egis ET5xx (Motorola edge 2021, berlna)

Fingerprint for the capacitive Egis sensor behind Motorola's signed trusted
app `egtzappf` (the booted slot's `modem` partition, `image/`, joined,
loaded unchanged), on
Denial's fingerprint stack: fprintd, libfprint's `uff` driver, the helper,
and `egis-worker`.

## How it works

- Transport: `/dev/qseecom_app` with `QCOM_QSEECOM_IOC_LOAD` and
  `QCOM_QSEECOM_IOC_SEND_DATA` (linux-perpetua's qseecom_app) and the SCM QSEECOM heap the
  device tree reserves. Power, reset and interrupt: `/dev/tee_fp`
  (`egistec,et516`, linux-perpetua's tee-fp).
- Message format and command flow were read from Motorola's
  `libets_teeclient`, `libets_fp_et5` and the fingerprint HIDL service; no
  vendor code is included.
- Enrollment is authorized the way the stock HAL does it, with nothing
  weakened:
  1. the app's challenge (extra subcommand 0xe);
  2. a hardware auth token for it from Denial's root broker
     (`/run/fingerprint-enroll/enroll.sock`), after the owner's PIN is
     verified by Motorola's keymaster64 Gatekeeper (`gatekeeper=qseecom`);
  3. the token, unpacked to the stock 80-byte record, to the app (subcommand 1);
  4. when the app answers -60, keymaster64's auth-token key for fingerprint
     use (keymaster command 0x205, type 2) is passed to the app unchanged
     (subcommand 0x10) and the token sent again. The worker never logs or
     keeps those bytes; the app verifies the token's MAC itself;
  5. subcommand 0xa with the challenge, subcommand 2, then init_enroll.
- Each touch: (init_enroll after the first) do_enroll until opcode 0,
  progress at block1 0x1c (100 = done), then final_enroll, which waits for
  the finger to lift. Opcodes: 4 wait for interrupt, 5 finger down, 6 timing
  mark, 7 sleep, 8 reset.
- Verify: init_identify, do_identify (word 0x4e0 returns 1 on a match, the
  print's id at block1 0x34, result at 0x14), final_identify. The id is
  accepted only if the app lists it.
- Files: the app's older GP file commands (0-3 on listener 0x7000) are served
  by `egis-gpfs.c`, inside `qseecom-secure-storage`
  (`gatekeeper/qseecom-secure-storage.c`), under
  `/var/lib/qseecom-secure-storage/egis`; the app keeps them encrypted.
- libfprint's `uff` driver needs the sensor's compatible
  (`uff/libfprint/uff.c`).

## Files

| File | Role |
|---|---|
| `egis.c`, `egis.h` | Load the app, its calls, opcodes, interrupt |
| `egis-gpfs.c`, `egis-gpfs.h` | The app's file commands, confined to its directory |
| `egis-worker.c` | The UFW1/UFF1 worker the helper starts as `egis-worker` |

`image/recipes/fingerprint-phonewave` builds `egis-worker` with the other
workers. The Egis app's older file commands
are served by `qseecom-secure-storage` (`gatekeeper/`), confined to
`/var/lib/qseecom-secure-storage/egis`.
