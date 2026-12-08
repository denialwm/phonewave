# lpi-gate

Generic AudioReach Low-Power Island (LPI) speech-gating daemon and CLI for
Qualcomm devices exposing `/dev/q6apm-lpi` (`linux-perpetua` #99,
`include/uapi/sound/q6apm-lpi.h`).

While the AP sleeps in `s2idle`, `lpi-gate` keeps a low-power detection graph
running in the ADSP's LPASS Island (`HEAP_ID=2`) on `VA_CODEC_DMA_TX_0`. When
speech or audio activity is detected, the ADSP wakes the AP and `lpi-gate`
delivers structured JSON events and coordinates handing off the shared VA ALSA
capture PCM (e.g., `MultiMedia5` at 16 kHz mono) to any downstream wakeword,
voice-assistant, or ASR engine.

Tested on OnePlus Pad 3 (`erhai`, SM8750): ~5 mA unplugged `s2idle` with
`adsp_island` 99.8%, `cxsd` 99.2%, and `ddr` 99.2%.

## Operation

`lpi-gate` loads a device's AudioReach `QC_ACD` graph/calibration blobs and a
stock eNPU sound model (such as `speech.eai` from the device's vendor
partition) via `Q6APM_LPI_IOC_OPEN` / `SET_CFG` / `REGISTER_CFG` /
`REGISTER_EVENT`. By default (`strip_hwaad = true`), it strips stock HW-AAD
parameters (`0x08001a70/71/72/80`) that block `cxsd`/`ddr` collapse and
overrides `HW_EP_MF_CFG` to the configured sample rate (16 kHz) so SW-AAD
runs inside LPASS Island.

Vendor ACDB blobs and `.eai` models are never stored in this repository;
device-specific mixer routing, subgraph/module IDs, and asset paths live in
`/usr/share/lpi-gate/<dt-compatible>.conf` (shipped in `devices/`, e.g.
`devices/oneplus,erhai.conf`) with an optional admin override at
`/etc/lpi-gate/lpi-gate.conf`. The systemd unit runs unprivileged as user
`lpi-gate` (member of group `audio`, with `70-q6apm-lpi.rules` setting
`/dev/q6apm-lpi` to `0660` group `audio`) and starts only when
`/dev/q6apm-lpi` and `/var/lib/lpi-gate/speech.eai` exist.

## Build and test

Requires a C11 compiler and `alsa-lib` development files. The kernel UAPI
header is vendored at `include/sound/q6apm-lpi.h`.

```sh
make
make check
sudo make install
```

## Client protocol

`lpi-gate` listens on a Unix stream socket (default
`/run/lpi-gate/control.sock`, group `audio`, mode `0660`) and emits one JSON
object per line on stdout (unless `-q`) and to every connected client:

```json
{"type":"ready","sample_rate":16000,"channels":1,"capture_pcm":"plughw:0,4"}
{"type":"speech","state":"detected","confidence":96,"module_iid":"0x4762","event_id":"0x800133d","timestamp_ns":123456789000}
```

Because `/dev/q6apm-lpi` and the ALSA VA capture PCM (`MultiMedia5`) share
`VA_CODEC_DMA_TX_0`, a downstream consumer acquires the PCM cleanly with
newline-terminated commands on the control socket:

- `HOLD` — Stops and closes `/dev/q6apm-lpi` and replies
  `{"type":"held","capture_pcm":"plughw:0,4","sample_rate":16000,"channels":1}`.
  The client can now capture 16 kHz mono audio with any engine.
- `RESUME` — Re-arms `/dev/q6apm-lpi` and replies `{"type":"resumed"}`.
  Disconnecting while holding also re-arms LPI automatically.
- `STATUS` — Reports `armed`, `holding`, and `capture_pcm`.

For simple scripts or one-shot handlers, pass `--exec CMD` (or set
`on_trigger = CMD` in the config file): `lpi-gate` pauses LPI, exports
`LPI_GATE_CAPTURE_PCM`, `LPI_GATE_SAMPLE_RATE`, `LPI_GATE_CHANNELS`,
`LPI_GATE_CONFIDENCE`, and `LPI_GATE_TIMESTAMP_NS`, spawns `CMD`
asynchronously (reaped via `SIGCHLD` so the control socket stays responsive),
and re-arms LPI when it exits.

On ADSP restarts (PDR/SSR), `/dev/q6apm-lpi` signals `POLLHUP`/`-ENODEV`;
`lpi-gate` emits `{"type":"adsp_disconnect"}`, closes the handle, waits for
`/dev/q6apm-lpi` to reappear, re-applies the configured mixer controls, and
resumes automatically.

## License

MIT
