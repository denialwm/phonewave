# fastrpc

Qualcomm's FastRPC userspace (github.com/qualcomm/fastrpc, BSD-3-Clause) for
the CDSP and the ADSP audio domain. The shared image installs fastrpc-audio.
Installing fastrpc adds the CDSP libraries, listener and udev rule.

- The CDSP udev rule starts cdsprpcd. A phone can also enable
  adsprpcd_audiopd.service from its boot tail to load stock audio modules
  from its tail's dsp/adsp, then from /run/dsp/adsp. The ADSP audio and
  sensor domains use separate listeners. hexagonrpcd continues to serve the
  sensors.
- The shells the CDSP runs a user process in (fastrpc_shell_3,
  fastrpc_shell_unsigned_3) are Qualcomm-signed images of each phone's stock
  firmware. They are not shipped: fastrpc-dsp-partition.service mounts the
  booted slot's dsp partition (falling back to the alternate slot on dual-boot
  phones when the booted slot's partition is blank) at /run/dsp, read-only
  (block device set read-only, journal never replayed).
  /usr/share/qcom/phonewave/dsp points there. /usr/lib/rfsa/adsp, the first of
  the library's default search paths, points to its cdsp/, so every phone finds
  its files with no per-model entry in /usr/share/qcom/conf.d. /usr/lib/dsp,
  the second, is for skeletons other packages install.
- Programs that use FastRPC run as a member of the fastrpc group.

Smoke test, with the test program and skeletons of the upstream source tree
built for the phone (repository test/: v75 skeletons run on the v79 CDSP):

    fastrpc_test -d 3 -U 1 -t linux -a v75

calculator and multithreading pass on an unsigned process; hap_example's
HAP_mem DMA-handle part needs a memory map the mainline fastrpc driver does
not offer.
