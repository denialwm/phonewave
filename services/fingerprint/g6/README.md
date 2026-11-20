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

The worker is not warm: each attempt opens the app's session again, which
takes about 3 to 4 s before the sensor is ready for a touch.
