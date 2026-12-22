# PipeWire patches

Patches the phones need on top of the PipeWire release Arch ships. The
recipe applies the ones `_patches` in `../PKGBUILD` lists, in that order.
To change the set, edit the list, raise `pkgrel` and run
`image/pack pipewire-audio-denial`.

- `hfp-set-role-on-profile-registration.patch`: the native HSP/HFP backend
  registers `/Profile/HSPAG`, `/Profile/HSPHS`, `/Profile/HFPAG` and
  `/Profile/HFPHF` without BlueZ's `Role` property. BlueZ then enables both
  client and server on each profile, so an AG-only phone also registers a
  client for the peer's HFP-HS UUID and auto-connects to the peer's HF
  service while the peer connects to its AG. That race fails the incoming
  AG connection with `Operation already in progress` (and `NewConnection`
  errors) unless the peer is trusted/configured HF-only. Passing
  `Role=server` for the AG profiles and `Role=client` for the HS/HF
  profiles makes each registration one-directional. Not upstream yet
  (PipeWire master still registers all four without Role, 2026-12-19).
