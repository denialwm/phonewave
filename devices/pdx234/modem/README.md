# Xperia 1 V radio (experimental)

The optional `modem` feature targets XQ-DQ72 with Sony Customized TW
67.2.A.3.178. It enables dmail, adds a read-only Sony QMI adapter and runs
the stock QMS client. The [standalone QMS project](../../../services/modem/qcom-qms-compat)
is included at source revision `9280e232e23cb46cb94284d60bb83e39ee7728b4`.
It can be built and tested independently of Phonewave.

## Build

Follow the [board build instructions](../README.md) with a kernel release
from [linux-perpetua #142](https://github.com/denialwm/linux-perpetua/pull/142).
Add trusted **raw ext4** images from the same stock release under
`$PHONEWAVE_VAULT/pdx234/modem/` named `vendor_a.img`, `system_a.img`
and `system_ext_a.img`. Keep the normal firmware snapshot in place.
The builder checks 43 modem, modem DT and IPA firmware files. The phone
must retain the matching stock modem partition.

Use Python 3.11+, GNU make, debugfs, readelf, a host C compiler, an
AArch64 GNU/Linux toolchain with static libc and Linux UAPI headers,
Cargo with Rust 1.88+ and the aarch64-unknown-linux-gnu target, and
erofs-utils with LZMA support. Prepare the locked dmail dependencies
before an offline build. Keep outputs and any Cargo target cache outside
the repository.

```sh
"$PHONEWAVE_KERNEL/devices/pdx234/check-modem" /path/to/release
export PDX234_FEATURES=modem
devices/pdx234/boot/build-boot.sh /path/to/release /path/to/new/boot.img
```

Only this option selects LZMA for the boot tail to fit the 96 MiB
partition. The image contains proprietary files and a carrier profile
derived from stock XML. Keep it private. No stock binaries, network
credentials, factory data or remote diagnostics are distributed here.
To remove the feature rebuild without `modem`.

## Runtime boundaries

- Phonewave's generator selects dmail through `phone.conf`. The drop-in
  uses the matching binary in the read-only boot tail. The preflight
  checks the modem remoteproc, RMTFS window and firmware hashes. A new
  data-enabled setting starts at zero. Existing preferences are preserved.
- The local Sony helper accepts requests from QRTR node 0 only. Its TA
  reader has a pinned read-only open mode, a private socket and a device
  cgroup limited to read access to TA. Only the size and read operations
  for the listed factory units are forwarded. No factory payloads are
  logged. RMTFS access is restricted by partition label.
- QMS waits for QRTR service 90. Its supervisor sets up separate PID and
  mount namespaces and fresh binderfs devices, sharing the host QRTR
  network. It needs root privileges during setup. Review numeric Android
  UID/GID mappings before deployment as there is no user namespace.
  See the [runtime notes](../../../services/modem/qcom-qms-compat/README.md).
- The board sets `DMAIL_INTERNET_PROFILE` to a root-only file. dmail
  rechecks SIM1, home PLMN, positive registration, non-roaming status and
  GID1 for the stock MVNO profile on each data session. A nonempty
  `/etc/dmail/apn.toml` takes precedence. Other networks follow normal
  APN selection. The feature does not configure IMS or change route priority.

## What passed on hardware

On Denial 0.7.5 the minimal control without QMS lost replies between
MPSS +295 and +315 s. With QMS, two full boots returned 30/30 fresh NAS
and DMS replies. A third boot had no external probing from uptime 75 to
423 s, then replied at 424 and 434 s without QMS or dmail restarts.
See the [measured timings and controls](../../../services/modem/qcom-qms-compat/TEST.md).

On SIM1 at home, a short IPv4 transfer over rmnet_data0 returned HTTP 200
with certificate verification enabled. The clock had to be correct and
the secondary link needed a temporary DNS route for the test domain.
Data and the temporary DNS route were turned off afterwards. A 5G
registration indicator does not establish NR throughput.

These measurements used a local development image. The packaged variant
uses the PR's dmail sources, omits the experimental IMS configuration
and diagnostics and uses the matching QMS libraries for the Sony helper.
It has passed host-side builds and extraction checks. It still needs a
boot test. Check fresh replies using `tools/probe.py` in the QMS directory
past MPSS +390 s and check service restart counts before testing data.
Voice, SMS, VoLTE, GNSS, roaming, SIM2, automatic DNS and route selection,
long idle and sustained transfers remain unverified.
