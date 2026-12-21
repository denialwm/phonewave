# usb-sleep-inhibit

Holds a `systemd-logind` `sleep` block inhibitor while a USB peripheral data
host is connected to the phone, so `s2idle` does not soft-disconnect the USB
gadget and drop SSH or other gadget functions.

## When it inhibits

USB data is considered active when either:

- Any `/sys/class/udc/<name>/state` reads `configured` (covers ECM, ACM, ADB,
  MTP and any other USB gadget function), or
- `/sys/class/net/usb0/carrier` reads `1` (covers the USB gadget network link
  even if a UDC driver does not report `configured`).

On a dumb wall charger (DCP or USB-PD without a USB host), UDC state stays
`not attached` (or `suspended`) and `usb0/carrier` stays `0`, so no inhibitor
is held and `s2idle` works normally. While inhibited, display blanking and
screen locking continue normally; only system sleep pauses until the cable is
unplugged.

## How it works

The daemon is strictly event-driven with no periodic polling timer when idle:

- Watches open `/sys/class/udc/<name>/state` descriptors with `POLLPRI` for
  kernel `sysfs_notify` state transitions.
- Listens on `NETLINK_ROUTE` (`RTMGRP_LINK`) for `usb0` link and carrier
  changes.
- Listens on `NETLINK_KOBJECT_UEVENT` for `udc`, `usb_gadget`, `power_supply`,
  `typec` and `net` uevents (refreshing UDC watches when controllers bind or
  unbind).
- Calls `org.freedesktop.login1.Manager.Inhibit("sleep", "phonewave-usb", "USB data connection active", "block")`
  over `sd-bus`, holding the returned file descriptor while USB data is active
  and closing it immediately on disconnect or `SIGTERM`/`SIGINT`.
- Watches `NameOwnerChanged` for `org.freedesktop.login1` so the inhibitor is
  re-acquired automatically if `systemd-logind` restarts while USB is connected.

## Build and test

```sh
make check
sudo make install
sudo systemctl enable --now usb-sleep-inhibit.service
```

`usb-sleep-inhibit --check` prints `active` or `inactive` once and exits.
