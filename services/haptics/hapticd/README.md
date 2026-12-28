# hapticd

A small Rust service for Linux vibration motors. Applications send D-Bus
requests; hapticd handles device access, timing, intensity and cancellation.
No desktop framework or client library is required.

## Build and install

Requires Rust 1.87+, pkg-config, libudev development files and D-Bus.

```sh
make
make check
sudo make install
sudo systemctl daemon-reload
sudo systemctl enable --now hapticd
```

The system service permits root, the users of active local login sessions (any
of their processes, their systemd user services too), and optional `allow_uids`
from its configuration. It uses logind to identify active sessions.
For systems without logind, configure the permitted UIDs explicitly.
`--session --config PATH` runs an isolated development instance for the same UID.

## Devices

Choose devices in `/etc/hapticd/config.json`. hapticd first reads
`/usr/lib/modules/<release>/hapticd/config.json`, where a phone's boot image
describes its own actuator; each setting `/etc` sets wins over it, and
`effects`, `min_duration_ms` and `min_intensity` merge per device ID. `--config PATH` reads only that file. Paths are
administrator-controlled; clients only see IDs. The standard backend is Linux evdev force feedback:

```json
{
  "default_device": "builtin",
  "devices": [
    {"id": "builtin", "backend": "evdev", "path": "/dev/input/by-path/platform-vibrator-event"}
  ]
}
```

Use the real stable path for your actuator. Alternatively, tag an input event
device with udev properties `HAPTICD_DEVICE=1` and `HAPTICD_ID=builtin`.
Only tagged devices are discovered automatically, so game controllers are not
selected accidentally. `70-hapticd-builtin.rules` tags a built-in vibrator:
a force-feedback input that is not on USB, Bluetooth or a virtual bus.
`evdev` requires working `FF_RUMBLE` support.

Drivers with `duration` and `activate` sysfs attributes can use:

```json
{"id": "builtin", "backend": "sysfs", "path": "/sys/class/leds/vibrator"}
```

If that driver also exposes an amplitude control, add `"gain": "gain"` and
`"gain_max": 128`, using the attribute and safe maximum documented by the driver.
Without these fields, intensity is reported unsupported and all nonzero levels
mean on. Strength is relative; different motors need different calibration.
### Stored effects

Some actuators store short waveforms, tuned for the motor, that play crisper
than a timed buzz: the Pixel 6's CS40L25A plays its wavetable through evdev
`FF_PERIODIC` with `FF_CUSTOM`, the waveform's index in `custom_data`.
`effects` names them, per device ID for tagged devices and as a field of a
configured evdev device, in words `name=index[@scale]`; the scale (default 1)
is the share of the requested intensity the waveform plays at:

```json
{"effects": {"builtin": "tick=2@0.5 click=2@0.7 heavy-click=2 texture-tick=9@0.5"}}
```

Use the names `tick`, `click`, `heavy-click` and `texture-tick` for those
roles, so one client call fits every phone that has them. A device without
an effect rejects it, and its clients play their own pattern instead.

### Spin-up floors

Eccentric rotating mass (ERM) motors need a minimum pulse duration and drive
level to overcome mechanical stiction, so short low-intensity UI taps can be
unfelt without a per-device floor. `min_duration_ms` (in milliseconds) and
`min_intensity` (`0.0..=1.0`, default `0.0`) can be set per device ID for
tagged devices or as fields of a configured device:

```json
{"min_duration_ms": {"builtin": 40}, "min_intensity": {"builtin": 0.55}}
```

For nonzero pattern steps, durations shorter than `min_duration_ms` are raised
to it and intensities remap linearly into `min_intensity..=1.0`, preserving
relative strength scaling while leaving zero-intensity pauses untouched.

Restart after configuration changes. Tagged devices that appear or go away
while hapticd runs (a driver that probes late, a reconnected device) are
picked up through udev; configured devices are not. `sudo hapticctl rescan`
rereads both and requires idle actuators.

## API and examples

System bus name `org.hapticd`, object `/org/hapticd/Haptics`, interface
`org.hapticd.Haptics1`:

| Method | Arguments → result |
|---|---|
| `ListDevices` | none → `(id, name, backend, supports_intensity)[]` |
| `Vibrate` | device ID, duration `u32` ms, intensity `f64` → effect `u64` |
| `PlayPattern` | device ID, `(duration_ms, intensity)[]` → effect `u64` |
| `ListEffects` | device ID → stored effect names `as` |
| `PlayEffect` | device ID, effect name, intensity `f64` → effect `u64` |
| `Cancel` | effect ID → nothing |
| `Rescan` | none → nothing; administrator only |

Empty device ID selects the configured default, or the sole available device.
Intensity is `0.0..=1.0`; zero is a pause. Requests allow 1–64 steps and at most
30 seconds total. A new request replaces the previous effect on that actuator.
The reply acknowledges starting playback; it does not wait for completion.
Only the submitting connection can cancel its effect. Disconnecting cancels all
its remaining effects. A stalled client cannot leave an indefinite vibration.
Properties: `DefaultDevice` and `MaxDurationMs`.

```sh
hapticctl list
hapticctl vibrate 15 0.3
hapticctl pattern 35:0.7,60:0,35:0.7
hapticctl effects
hapticctl effect click 1.0
```

Keep a persistent D-Bus connection in applications. The CLI waits for playback
before exiting; a one-shot `busctl call` disconnects and cancels its request.
The daemon blocks while idle; it does not poll the motor.

Tests use a private D-Bus and temporary fake sysfs files. An optional kernel
force-feedback test creates a motorless virtual device via `/dev/uinput`:
`cargo test --test evdev -- --ignored` (requires access to `/dev/uinput`).
