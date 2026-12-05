# mtk-ccci-fsd

Open-source userspace NVRAM filesystem and RPC proxy for MediaTek integrated
cellular modems driven by `mtk_ccci` (tested on OnePlus Nord CE 2 5G, MT6877).

## What it does

- Mounts `nvdata`, `nvcfg`, `protect1`, and `protect2` read-only under
  `/run/mtk-ccci-fsd/ro/` and layers a tmpfs overlayfs at
  `/run/mtk-ccci-fsd/merged/` so the phone's flash NVRAM partitions are never
  modified.
- Serves MediaTek CCCI_FS TLV requests on `/dev/ccci_fs` (including bit-31
  fragmented reads and writes up to 16 KiB) and userspace RPC queries on
  `/dev/ccci_rpc`.

## Build

```bash
make CC=/mnt/development/denial-os/cross/aarch64-linux-gnu-gcc-droidloom
```
