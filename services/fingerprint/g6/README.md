# Goodix G6 (Pixel 6)

The Pixel 6's under-display optical sensor on `oriole` is a Goodix G6
behind the stock signed `g6.app`, which runs unchanged in Trusty:
`trusty-apploader` loads it from the tail's `firmware/trusty/` at boot, and
`trusty-storage` keeps its prints. No Android HAL or vendor userspace is
involved. The kernel side is linux-perpetua's `drivers/misc/tee-fp.c`
(`/dev/tee_fp`: power, reset, interrupt) and the S6E3FC3 panel driver's
`/dev/fp_illumination`, which lights the circle with the panel's local high
brightness mode.

`g6-worker` drives the app as the stock HAL (`libgf_hal`) does, from a
trace of it on a stock Pixel 6: the app's session over Trusty IPC with a
shared dma-buf, the sensor and algorithm init, the factory calibration
from the `mfg_data` partition (read only), then per touch the sensor's
sleep and wake (without it the image fails its CRC), the capture and the
image read at the sensor's centre, and the enrollment or comparison.
`g6-packets.h` holds the packets; `test-packets.c` checks them against the
trace, and every build of the recipe runs it.

An enrollment needs a PIN token for the app's challenge: from Denial's
enrollment broker, as on the Goodix phone (`../goodix/goodix-authorization.h`),
signed by Trusty's Gatekeeper (`../gatekeeper`) with the key
`trusty-keymaster` agrees at boot.

## The resident session

The app's setup takes seconds (its algorithm, the calibration and the
prints, 3 to 5 s), and Denial starts an attempt at every lock-screen wake.
So the session stays open, as the stock HAL keeps it: `g6-resident.service`
runs `g6-worker serve`, which opens it once, after `trusty-apploader` and
`trusty-keymaster` and before fprintd, and keeps the sensor initialized and
asleep between requests. The phone's tail turns it on.

Like the Goodix worker's resident mode, it listens on
`/run/phonewave-fingerprint/worker.sock` (root only) and takes one
`UFFC1 <operation> [id]` request at a time; `g6-worker`, started by the
helper as usual, checks that the server is root and the same program, hands
it the attempt and relays the helper's commands and the records. The helper
sees no difference. After each request the authentication ends and the
sensor sleeps; a session whose Trusty call failed is closed and opened
again. Without the service the worker opens a session of its own for the
attempt.
