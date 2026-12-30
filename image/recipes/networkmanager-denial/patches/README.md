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
  WoL/WoWLAN devices up across resume, letting activated Wi-Fi WoWLAN devices
  keep their active DHCP lease (which `n-dhcp4` renews on `CLOCK_BOOTTIME`)
  without forcing a teardown and ACD cycle on every short wake.
- `wowlan-wake-on-unicast.patch`: When configuring WoWLAN `disconnect` on a
  station interface, attach a single `NL80211_WOWLAN_TRIG_PKT_PATTERN`
  matching the interface's own 6-byte unicast destination MAC so incoming push
  notifications and TCP keepalives wake the phone while broadcast and
  multicast traffic stay filtered in firmware, falling back to plain
  `disconnect` on drivers without pattern support.
