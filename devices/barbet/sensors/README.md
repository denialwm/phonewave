# Sensors

The Barbet sensors (LSM6DSR accelerometer and gyroscope, TCS3701 ambient light
and proximity, MMC56X3X magnetometer, ICP101XX pressure) run on the ADSP's
sensor process. The stack is the shared one: `hexagonrpcd` serves the process
its files over FastRPC, the process publishes SEE on QRTR (service 400), and
`steinerd` reads SEE and exposes it on D-Bus as `org.steinerd.Sensors1`.
Denial takes the screen rotation from steinerd. Kernel work: none — the
FastRPC node comes with the SoC dtsi.

```
boot → ADSP remoteproc → sensor process waits for a file server
  → /dev/fastrpc-adsp appears → hexagonrpcd starts after it
  → the process reads config, socinfo and its registry through it
  → SEE on QRTR (service 400) → steinerd
  → org.steinerd.Sensors1 → Denial (rotation, automatic brightness)
```

The shared `hexagonrpcd` package and its `stock-sensors` step are described in
`services/sensors/hexagonrpcd/README.md`. Barbet's boot tail adds the device
data they need:

- `hexagonrpcd/registry.conf` asks for the registry to be generated from
  vendor's sensor JSONs (`platform=MTP`, `soc_id=400`) instead of copying
  persist's. The sensor process compiles the JSONs itself; serving persist's
  registry asserts in `SNS_REG_INIT` and takes the whole ADSP down.
- `hexagonrpcd/socinfo/` carries the platform attributes the ADSP expects on
  top of the kernel's `soc_id` and `revision`.
- `steinerd/top` says which sensor-core axis points at the screen's top edge —
  barbet's LSM6DSR sits with `-x` up in portrait.

## Verification

```sh
steinerctl list                      # what the sensor core offers
busctl get-property org.steinerd /org/steinerd org.steinerd.Sensors1 Orientation
```

Verified on the device (2026-11-30, kernel 7.3.0+): portrait, both landscape
directions and the return to portrait rotate the screen correctly with the
rotation lock off; automatic brightness follows the ambient light;
accelerometer, gyroscope, magnetometer (ASH_CAL), proximity and ambient light
all stream.

## Known limitations

- The mount matrix the firmware reports is all zero; steinerd falls back to
  the identity matrix, which matches this device.
- Compass is a fused virtual sensor; it needs a magnetometer calibration pass
  before its heading is usable.
- The pressure sensor (ICP101XX) does not appear in the sensor list yet; its
  config JSON is served, so it is a steinerd sensor-type gap, not a serving
  one.
