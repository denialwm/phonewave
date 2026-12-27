# Qualcomm 3D Sonic QFS4008 (`qfp`)

Native worker for Qualcomm's ultrasonic fingerprint sensor (QFS4008, trusted
app `fp_qcom_v1`) over upstream `qcomtee` (`/dev/tee0`) and `/dev/tee_fp`.

- `qfp-protocol.h`: wire request builders and response parsers for `fp_qcom_v1`,
  including unpacking Gatekeeper's 69-byte `hw_auth_token_t` into Qualcomm's
  naturally-aligned 80-byte `auth_token` and strict decimal finger ID parsing.
- `qfp-files.h`: confined Legacy FS (`0x0a`) listener. Factory BGE calibration
  is served strictly read-only from `/var/lib/phonewave-fingerprint/calibration`;
  Linux templates live in `/var/lib/phonewave-fingerprint/templates` under user
  ID `"941003"` so dual-boot Android enrollments on slot A are never touched.
- `qfp-worker.c`: UFF1/UFW1 worker used by the shared helper with
  `Contact=touch` and `Warm=true`. Keeps the sensor warm across verification
  misses for 5 seconds on `/run/phonewave-fingerprint/verify.sock` to avoid
  reloading the ~18 MB of BGE calibration files on retries.
- `test-protocol.c`, `test-files.c`: host unit tests built and run under ASan
  and UBSan by `image/recipes/fingerprint-phonewave/PKGBUILD`.
