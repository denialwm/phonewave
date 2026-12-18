# Disk-key KeyMint backends

TEE-agnostic KeyMint backend interface (`keymint-backend.h`) and per-TEE
clients for standard disk encryption, where TrustZone releases the disk key
only after Gatekeeper verifies the lock PIN.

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
`km-messages.c`.

These backends do not bind `/run/keymint/worker.sock`, so Droidloom does not
treat this narrow disk-key subset as a full Android KeyMint service.

## Backends

- **Beanpod (`keymint=beanpod` in `phone.conf`)**: `keymint-beanpod.c` talks
  to the stock signed Beanpod KeyMint TA (`c09c9c5d-aa50-4b78-b0e4-6eda61556c3a`)
  over `/dev/tee0` using AOSP `system/keymaster` (`android_keymaster_messages`)
  framing. `beanpod-keymint-setup.service` runs at boot after
  `beanpod-daemon.service`. Boot versions come from
  `/usr/lib/modules/<release>/keymint.conf` when present, falling back to
  `/run/stock-firmware/vendor/build.prop`.

## Tests

Host encoding and allowlist tests:

```sh
python3 test_km_messages.py
```

On-device verification (Beanpod):

```sh
/usr/lib/phonewave-keymint/beanpod-keymint-selftest
```
