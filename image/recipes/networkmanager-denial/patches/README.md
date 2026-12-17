# NetworkManager patches

Patches the phones need on top of the NetworkManager release Arch ships. The
recipe applies the ones `_patches` in `../PKGBUILD` lists, in that order. To
change the set, edit the list, raise `pkgrel` and run
`image/pack networkmanager-denial`.

- `keep-wowlan-connected-on-wake.patch`: NetworkManager skips tearing down
  Wake-on-LAN / Wake-on-WLAN devices on `PrepareForSleep(true)` so Wi-Fi stays
  associated during `s2idle`, but on `PrepareForSleep(false)` `do_sleep_wake()`
  belatedly marks them `NM_UNMANAGED_MANAGER_DISABLED` and tears them down
  anyway, causing a 4-8 s deauth/scan/reconnect cycle on every wake. Keep
  WoL/WoWLAN devices up across resume and call
  `nm_device_update_dynamic_ip_setup(device, "wake up")` to renew DHCP leases
  in place without dropping the link or open TCP sockets.
