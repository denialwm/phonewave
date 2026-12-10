# qcom-keymint

Host-side proxy daemon for Qualcomm OneKeyMint (`keymaster64`) over `/dev/tee0`
(`qcomtee`). Built for Qualcomm devices with `qcomtee` and OneKeyMint such as
`nx809j` (Nubia RedMagic 11 Pro, SM8850).

## Protocol

Listens on `/run/keymint/worker.sock` (`AF_UNIX`, `SOCK_STREAM`, `root:root`,
`0600`). Keeps `/dev/tee0` outside Android cells.

Each message is length-prefixed:
- Request: `uint32_le len` (`1..32764`) + raw `kmr-wire` `PerformOpReq` CBOR
  (without Qualcomm's `0x0000dead` prefix).
- Response: `uint32_le len` (`1..32768`) + raw `kmr-wire` `PerformOpRsp` CBOR.

## Safety guarantees

Every request passes through `keymint-filter.c` before reaching QTEE:
- Strictly denies destructive and provisioning ops (`DeleteAllKeys`,
  `DestroyAttestationIds`, `ConvertStorageKeyToEphemeral`,
  `SharedSecretComputeSharedSecret`, `SendRootOfTrust`, `SetBootInfo`,
  `SetAttestationIds`, unknown opcodes).
- Strictly rejects `Tag::RollbackResistance` (`-67`), `Tag::StorageKey` (`-77`),
  `Tag::BootloaderOnly` (`-39`), and `Tag::EarlyBootOnly` (`-39`) across
  `GenerateKey`, `ImportKey`, `ImportWrappedKey`, and `UpgradeKey` so Droidloom
  cannot consume RPMB rollback slots or affect a dual-booted stock Android slot.
- Handles `SetHalInfo` idempotently (once per boot) and `DeviceEarlyBootEnded`
  synthetically so client/cell restarts do not disrupt QTEE boot state.

## Tests

```sh
python3 test_keymint_filter.py
```
