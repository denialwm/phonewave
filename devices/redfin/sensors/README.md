# Sensors

The Pixel 5's sensors (LSM6DSR accelerometer and gyroscope, LIS2MDL
magnetometer, TCS3701 ambient light and proximity, BMP380 pressure) run on
the ADSP's sensor process. The stack is the shared one: `hexagonrpcd` serves
the process its files over FastRPC, the process publishes SEE on QRTR
(service 400), and `steinerd` reads SEE and exposes it on D-Bus as
`org.steinerd.Sensors1`. Denial takes the screen rotation from steinerd and
the screen's light from the core. Kernel work: none; the FastRPC node comes
with the SoC dtsi.

```
boot → ADSP remoteproc → sensor process waits for a file server
  → /dev/fastrpc-adsp appears → hexagonrpcd starts after it
  → the process reads config, socinfo and its registry through it
  → SEE on QRTR (service 400) → steinerd
  → org.steinerd.Sensors1 → Denial (rotation, automatic brightness)
```

The shared `hexagonrpcd` package and its `stock-sensors` step are described in
`services/sensors/hexagonrpcd/README.md`. Redfin's boot tail adds the device
data they need:

- `hexagonrpcd/registry.conf` asks for the registry to be generated from the
  vendor's sensor JSONs (`platform=MTP`, `soc_id=400`). Redfin's sensor
  process is the SM7250 one: given the vendor JSONs beside persist's registry
  it recompiles them and tries to write `temp.json`/`sns_reg_version` through
  the read-only served tree, leaving only the calibration and step services
  (no accel, gyro, mag, light, proximity or pressure). With the generated MTP
  registry all physical sensors enumerate (the first listing takes about a
  minute after the ADSP restarts). Keeping `sensors/config` empty and serving
  persist's registry directly also works, but `stock-sensors` always copies
  the vendor JSONs, so the generated registry is what a Phonewave boot uses.
- `hexagonrpcd/socinfo/` carries the platform attributes the ADSP expects on
  top of the kernel's `soc_id` and `revision`: redfin is
  `hw_platform`/`g_hw_platform` `OEM`, platform version `0xB000E` (plus the
  machine/family values the ADSP expects).
- `steinerd/top` says which sensor-core axis points at the screen's top edge:
  `-x` on redfin (verified upright/landscape/upside-down physically on
  2026-12-20; `+x` reported upside down).
- `steinerd/mag` gives the LIS2MDL's axes against the screen: `x=+y y=+x
  z=+z`. Redfin's magnetometer is mounted differently from the LSM6DSR;
  without the map a calibrated compass read 180° reversed (verified fixed
  physically on 2026-12-20).

The kernel device tree has no AP-side sensor nodes: the four chips are on the
Snapdragon Sensor Core in the stock ADSP firmware. The sensor core's mount
matrix is all zero, so steinerd falls back to the identity matrix, and the
firmware publishes no rotation vector; steinerd fuses the compass itself over
accel, gyro and the `mag_cal`-corrected magnetometer.

## Verification

```sh
steinerctl list                      # what the sensor core offers
busctl get-property org.steinerd /org/steinerd org.steinerd.Sensors1 Orientation
```

Checked on the device: `stock-sensors` generates the registry from the
vendor JSONs and `/dev/fastrpc-adsp` comes up; `steinerctl status` reports
all supported sensors (`HasAccel`, `HasCompass`, `HasGyro`, `HasLight`,
`HasOrientation`, `HasPressure`, `HasProximity`, `HasSteps`) true within
about a minute of boot, with `hexagonrpcd@adsp` and `steinerd` active.
`sscctl list` enumerates LSM6DSR accel/gyro, LIS2MDL mag, TCS3701
light/proximity and BMP380 pressure, and `sscctl light` streams lux.
