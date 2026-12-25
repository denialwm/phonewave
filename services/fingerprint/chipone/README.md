# Chipone side sensor (`fngap64`)

The Moto G42's (`hawao`) capacitive side sensor, chip ID 0x73xx. The vendor's
signed app is a legacy QSEE app: it loads through `/dev/qseecom_app`, from the
modem partition (`/run/stock-firmware/image`), and drives the sensor's SPI bus
itself. `/dev/tee_fp` gives power, reset and the interrupt.

- `chipone-worker.c`: the worker, and with `serve` the resident session
  (`system/chipone-resident.service`), which keeps the app, its token key and
  its database loaded and the sensor asleep between requests.
- `chipone-files.h`: the app's single file calls (listener 0xa): opens, sizes,
  checks of the folders above, the final rename.
- `chipone-gpfs.h`: the app's whole-file reads and writes (GPFS, 0x7000, with
  absolute paths). `qseecom-secure-storage` owns that listener and serves these
  for `user_data` and `user_data.bak` in
  `/var/lib/phonewave-fingerprint/chipone`, by exact name.
- `test-files.c`: host test of both, with made-up bytes.

What to know before changing it:

- **The PIN must be in TrustZone** (`gatekeeper=qseecom`,
  `secure-storage=qseecom`): the app adds a finger only with a token that
  Gatekeeper signed for its challenge, and wants it with each image.
- The app wants keymaster64's wrapped token key before its setup.
- Reset the sensor before every look at the zones and every arming, and count
  interrupts only after arming: the reset raises one.
- A finger the app could not save stays in its memory and the same finger is
  then a duplicate, so the worker deletes it.
- The worker only sends the commands on its list. 0x24 is not on it and must
  not be: it appears to copy a captured image out to Linux. The app's scores
  and tokens go unread, and nothing logs its payloads.
