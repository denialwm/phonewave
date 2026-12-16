# rfsd

The remote file system of a Samsung Shannon modem (the Pixel 6's s5123).
The modem keeps no files of its own. While it runs, it opens, reads and
writes the AP's over its RFS port: it saves its NV (the modem's settings and
calibration) and its efs files, and reads the carrier configurations it
loads. On Android a vendor daemon of the same name answers; this one is
Phonewave's.

It never writes the stock partitions:

| The modem asks for | rfsd uses |
| --- | --- |
| NV id 1, 2, 3 (`nv_normal.bin`, `nv_user.bin`, `nv_protected.bin`) | `STATE/nv/`, copied from the stock efs on the first start |
| an absolute path naming `confpack` or `carrierconfig` | the images folder, read-only (`images=`) |
| any other absolute path | refused |
| a relative path (`/mnt/vendor/efs/` on Android) | `STATE/efs/`, a copy of the stock efs (`efs=`) made on the first start |

Paths take plain names only (no `..`), and links in the images folder may
not lead out of it. `STATE` is systemd's `StateDirectory`, `/var/lib/rfsd`.
The modem boots from the stock NV (the kernel loads it); what it saves here
is not fed back.

Usage: `rfsd [--trace] PORT`; `--trace` logs each frame's first bytes.
udev starts `rfsd@<port>.service` when a port `wwanNrfsM` appears
(`packaging/70-rfsd.rules`), and the unit stops when the port goes away. The
phone's boot image tail names the two folders in `rfsd.conf`:

```
images=/run/stock-firmware/modem/images/default
efs=/run/stock-firmware/efs
```

and orders the unit after the mounts in `rfsd@.service.d/<device>.conf`.

## Protocol

Little endian. Every frame: u16 command, u16 sequence number, u32 length of
what follows; one frame per read and write on the port.

| Command | From the modem | From the AP |
| --- | --- | --- |
| 1 | ack of read data {status, id} | read data {id, offset, n, data[n]} |
| 2 | write data {status, id, n, data[n]} | asks for write data {id, offset, n} |
| 3 | status {status, id} | status {status, id}; after an OPEN, the file size follows while the length stays 8 |
| 4 | OPEN {id, ?, path[256], flags at 0x108}; a short frame means flags 0x42 | |
| 5 | CLOSE {id} | |
| 6 | IO {id, i32 offset (-1: where the last one ended), size, op (1 read, 2 write)} | |
| 7, 8, 0x101, 0x102 | NV protect, backup and the like: answered with status 0 | |

Data goes in pieces of at most 2012 bytes. A read: the AP sends a piece, the
modem acks it, and so on; after the last ack, status 0 under the IO's
sequence number, or 8 (end of file) when the file ends first. A write: the AP
asks for each piece, and answers the last with a status. Status codes: 0 ok,
1 bad path, 3 I/O error, 4 not allowed, 6 bad id, 8 end of file.

Seen on the Pixel 6 (2026-11-30): about 10 s after it comes online, the modem
writes 179906 bytes of NV id 3 and 134544 of id 1 at offset 0, into the
512 KiB files. Android's efs holds `nv_protected.bin.tmp` (179908 bytes)
and `nv_normal.bin.tmp` (136050) beside the `.bin` files, so Android
likely keeps these writes apart and builds the NV from them. Unknown; it
matters only if the modem should ever boot from what it saved.

Sources: the protocol as oriole-rfsd of pixel6-mainline-nura (same author,
2026-10) recorded it from the stock daemon's traffic; rfsd is a new
implementation of it.

## Build

`make` (cargo), `make check` (fmt, clippy, tests), `make install`. No
dependencies outside std. `image/pack rfsd` builds the phones' package.
