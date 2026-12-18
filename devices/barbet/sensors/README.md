# Sensors

The Barbet sensors (LSM6DSR accelerometer and gyroscope, TCS3701 ambient light
and proximity, MMC56X3X magnetometer, ICP101XX pressure) run on the ADSP's
sensor process. The stack is the shared one: `hexagonrpcd` serves the process
its files over FastRPC, the process publishes SEE on QRTR (service 400), and
`steinerd` reads SEE and exposes it on D-Bus as `org.steinerd.Sensors1`.
Denial takes the screen rotation from steinerd. Kernel work: none; the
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
- `steinerd/top` says which sensor-core axis points at the screen's top edge:
  barbet's LSM6DSR sits with `-x` up in portrait.
- `steinerd/mag-top` says `+y`: the core passes the MMC56x3 magnetometer on
  in the screen's own axes, not the LSM6DSR's. Measured flat with the top
  edge to north: less the fitted bias the field reads (-10, 44) µT in x
  and y, so +y is north; taken in `-x` the heading came out 90 degrees
  short.

## Verification

```sh
steinerctl list                      # what the sensor core offers
busctl get-property org.steinerd /org/steinerd org.steinerd.Sensors1 Orientation
```

Verified on the device (2026-12-03, kernel 7.3.0+) with the shared
`hexagonrpcd`: accelerometer, gyroscope, magnetometer, proximity, ambient
light and pressure all stream, and automatic brightness follows the light.
Screen rotation was verified on 2026-11-30 and uses the same steinerd service.
After the ADSP restarts, the core takes about a minute before it lists the
physical sensors.

## Known limitations

- The mount matrix the firmware reports is all zero; steinerd falls back to
  the identity matrix, which matches this device.
- The sensor core offers no rotation vector: this sensor firmware has no
  fusion (stock Android fused the rotation vector in its own sensor HAL).
  steinerd fuses the compass itself from the accelerometer, gyroscope and
  magnetometer; verified against the raw field's geometry to within a
  degree, holding ±0.6 degrees at rest.
- `mag_cal` sends one event, bias 0 and accuracy 0, and never learns, so
  steinerd fits the magnetometer's hard-iron bias itself. On this phone it
  sits near (-33, -17, 35) µT in a 60 µT field; HeadingAccuracy stays 0
  until the phone has been turned every way for half a minute.
