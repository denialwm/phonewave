# Disk-key KeyMint backends

TEE-agnostic KeyMint backend interface (`keymint-backend.h`), per-TEE
clients, and the root-only socket worker (`/run/phonewave-keymint/disk.sock`)
for standard disk encryption, where TrustZone releases the disk key only
after Gatekeeper verifies the lock PIN.

## Interface

`keymint-backend.h` exposes only the operations needed for hardware-backed
disk key wrapping:

- `keymint_backend_open` / `keymint_backend_close`
- `keymint_backend_setup`: idempotent boot setup (OS/patch levels, HAL info,
  and shared-HMAC readiness check or single-participant agreement if needed)
- `keymint_backend_generate_key`: AES-256-GCM bound to `USER_SECURE_ID` with
  `HW_AUTH_PASSWORD` and no auth timeout (fresh token required per use)
- `keymint_backend_begin` / `keymint_backend_update` /
  `keymint_backend_finish` / `keymint_backend_abort`
- `keymint_backend_upgrade_key` / `keymint_backend_delete_key`

All other KeyMint commands (`DeleteAllKeys`, `DestroyAttestationIds`,
`ImportKey`, `ImportWrappedKey`, `ExportKey`, `EarlyBootEnded`,
`DeviceLocked`, RKP/attestation ops, unknown opcodes) and forbidden tags
(`RollbackResistance`, `RollbackResistant`, `StorageKey`, `BootloaderOnly`,
`EarlyBootOnly`, `NoAuthRequired`, `AuthTimeout`) are refused by
`km-messages.c` and `km-qti-messages.c`.

`keymint-disk-worker.c` exposes `keymint-backend.h` on a root-only (`0600`,
`SO_PEERCRED uid == 0`) AF_UNIX socket at `/run/phonewave-keymint/disk.sock`
for `phonewave-encryption`. One connection holds one backend session across
`BEGIN -> Gatekeeper VERIFY -> FINISH` and aborts any open operation handle
automatically on disconnect or error.

These backends never bind `/run/keymint/worker.sock`, so Droidloom does not
treat this narrow disk-key subset as a full Android KeyMint service.

## Backends

- **Beanpod (`keymint=beanpod` in `phone.conf`)**: `keymint-beanpod.c` talks
  to the stock signed Beanpod KeyMint TA (`c09c9c5d-aa50-4b78-b0e4-6eda61556c3a`)
  over `/dev/tee0` using AOSP `system/keymaster` (`android_keymaster_messages`)
  framing. `beanpod-keymint-setup.service` runs at boot after
  `beanpod-daemon.service`, and `beanpod-keymint-disk.socket` activates
  `beanpod-keymint-disk-worker`.
- **Qualcomm QTI (`keymint=qcom-qti` in `phone.conf`)**: `keymint-qcom-qti.c`
  talks to the already-loaded `keymaster64` TA on SM8550 over `/dev/tee0`
  (`libqcomtee`) using Qualcomm's numbered-CBOR dialect (`km-qti-messages.c`).
  `qcom-qti-keymint-setup.service` runs at boot after
  `goodix-secure-storage.service`, and `qcom-qti-keymint-disk.socket`
  activates `qcom-qti-keymint-disk-worker`.
- **Qualcomm QTI over QSEECOM (`keymint=qcom-qseecom` in `phone.conf`)**: the
  same `keymint-qcom-qti.c`, with `/dev/qseecom_app` in place of `/dev/tee0`
  (`qti-transport.h`: `qti-transport-qcomtee.c` or `qti-transport-qseecom.c`),
  for SM8350 and SM6225. Its `keymaster64` is Keymaster 4, which the backend tells by the
  missing timestamp tokens: four commands have their older numbers, the
  associated data travels with UPDATE or FINISH, and a new key comes back as
  the bare blob. It asks `qseecom-secure-storage.service` for the time (listener
  0x0b) to make a key, and a key made for a PIN not verified since it was
  enrolled can never be used. `os_patchlevel_yyyymm=1` in `keymint.conf` sends
  the OS patch level as YYYYMM to a TA that takes days too (hawao). Units: `qcom-qseecom-keymint-setup.service` and
  `qcom-qseecom-keymint-disk.socket`.
- **Qualcomm OneKeyMint (`keymint=qcom` in `phone.conf`)**:
  `keymint-qcom-onekm.c` talks to the already-loaded `keymaster64` TA on
  SM8850 over `/dev/tee0` (`libqcomtee`) in AOSP kmr-wire CBOR behind the
  `0x0000dead` prefix (`km-onekm-messages.c`), the same TA and dialect
  `qcom-keymintd` serves to Droidloom. `qcom-onekm-keymint-setup.service`
  only checks the shared auth-token HMAC (agreeing it with KeyMint as the
  single participant when nobody has) and reads the hardware info; it never
  sends SetHalInfo or SetBootInfo, so Android's keys keep the OS and patch
  levels Droidloom sets and the disk key needs no `keymint.conf`.
  `qcom-onekm-keymint-disk.socket` activates `qcom-onekm-keymint-disk-worker`.

Boot versions (Beanpod and QTI) come from
`/usr/lib/modules/<release>/keymint.conf` when present, falling back to
`/run/stock-firmware/vendor/build.prop`.

## Tests

Host ASan/UBSan tests (`test_km_messages`, `test_km_qti`, `test_km_onekm`,
`test_disk_worker`)
run automatically during `phonewave/image/pack phonewave-keymint`.

On-device verification:

```sh
/usr/lib/phonewave-keymint/beanpod-keymint-selftest
/usr/lib/phonewave-keymint/qcom-qti-keymint-selftest
/usr/lib/phonewave-keymint/qcom-qseecom-keymint-selftest
/usr/lib/phonewave-keymint/qcom-onekm-keymint-selftest
```

The selftests enroll only isolated Gatekeeper test identities (941997 to
941999), never the person's 941003, and delete the key they make.
