# clat

IPv4 on an IPv6-only mobile data session, as Android's clatd gives it: the
client side of 464XLAT (RFC 6877). Some carriers give phones IPv6 only and
reach IPv4 through NAT64; Felix, on Vodafone Australia, is one. Without a
CLAT, IPv4 sites still work by name through the carrier's DNS64, but an IPv4
address, an IPv4-only program, and anything the phone shares over USB or a
tunnel do not.

dmail starts `clat.service` when the network gives a data session IPv6
only, and `clat` runs [tayga](https://github.com/apalrd/tayga):

- the phone's IPv4 address is `192.0.0.1` on the `clat` link, with an IPv4
  default route at metric 12000: below the USB gadget's fallback route to
  the PC (15000), above Wi-Fi's;
- tayga maps it to `fd64::2` and IPv4 destinations into the carrier's
  NAT64 prefix, which `clat` reads from `ipv4only.arpa` (RFC 7050) through
  the carrier's DNS64;
- `fd64::/64` is masqueraded onto the session's own IPv6 address, so a new
  address on every session needs nothing.

The unit is bound to `rmnet_data0`: when the session ends, dmail removes
the link and systemd stops `clat`, which takes its link down and puts back
the forwarding and `accept_ra` settings it changed. On a phone with IPv4
data, or no SIM, it never runs.

## Build and install

```sh
make check
sudo make install
```

The phones get it from the `clat` recipe (`image/recipes/clat`), which also
builds tayga.

## License

MIT; tayga is GPL-2.0.
