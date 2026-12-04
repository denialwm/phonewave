# stylus-link

Lets an OPP stylus draw: it passes the stylus' handshake between the touch
controller and the stylus' Bluetooth link, as the stock Android of the
OnePlus Pad 4 does with its Stylo Pro.

Such a stylus transmits only once it knows the panel's scan timing. After
each stylus enable the touch controller emits an uplink frame with that
timing; the stylus takes it over Bluetooth, and its answers go back to the
controller as downlink commands. The real tip pressure and the barrel button
also travel over Bluetooth, not through the controller. The kernel driver
(`Documentation/ABI/testing/sysfs-driver-input-nt36536`) exposes the three
ends:

| Attribute | What |
|---|---|
| `pen_uplink` | the last uplink frame, "<seq> <type> <len> <hex>"; a change uevent announces each |
| `pen_downlink` | the stylus' answers, one command per write |
| `pen_input` | `pressure <n>` and `button <1\|2> <0\|1>` into the pen input device |

The protocol is the one John Stockdale worked out from the stock stack and
proved on the Pad 4 in his `iceland-pen` daemon.

## What it does

- Finds the touch controller by its `pen_uplink` attribute, and the stylus
  among BlueZ's bonded devices by its timing characteristic
  (`0783b03e-8535-b5a0-7140-a304d2495cbb`). Nothing in it names a device.
  The stylus' address is kept in `/var/lib/stylus-link/stylus`, so that it is
  asked to connect after a restart before its characteristics are known.
- Asks the stylus to connect every 15 s while it is not; it sleeps while idle
  and docked, so most attempts go unanswered. Pairing is accessory-pair's job.
- Once BlueZ has the stylus' services, turns its notifications on and sends
  the controller's last frame.
- On every new uplink frame writes its payload to the timing characteristic
  with response, then sends `cfg_id 1`, `pen_info 2`, `con_sta 1`,
  `timing_ack 1` and `hopfrq_ack 1`.
- Mirrors the pressure stream (`aa 01 01 02 <u16 LE>` on the timing
  characteristic, about 140 Hz while the tip is down) to `pen_input`, and
  whether the tip is pressed to `pen_downlink` (`press 0|1`, on change).
- Mirrors the barrel button (`180938ac-…`: `02` pressed, anything else
  released; a press while down is a release and a press) as button 1,
  `BTN_STYLUS`.
- Sends the timing again 400 ms after the stylus' console prints
  `sleep exit`: it applies the timing only while awake.
- While the stylus is awake (connected, or from `sleep exit` to `sleep
  enter`), holds the built-in panels at 120 Hz through Denial's control
  socket (`refresh.hold`, protocol 1): the controller senses the stylus only
  at that rate. Denial switches only where the panel does so without a
  modeset, so the screen never blanks; once the stylus sleeps or goes, the
  panel returns to the user's rate. Without Denial nothing happens.

Every image carries it; a device whose touch controller brokers an OPP
stylus turns it on from its boot image's tail
(`systemd/system/multi-user.target.wants/stylus-link.service`). Started
before the touch driver has bound, it waits for the controller.

## Build and install

Requires Rust 1.87+, pkg-config, libudev development files, D-Bus and BlueZ.

```sh
make
make check
sudo make install
```

## Logs

`journalctl -u stylus-link` shows `controller /sys/devices/...`, `stylus
connected: N characteristics, notifications on`, each `uplink #N type T:
<hex>`, `timing block #N ... -> stylus`, every downlink, and the stylus'
console lines.
