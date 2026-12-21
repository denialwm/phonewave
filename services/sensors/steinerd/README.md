# steinerd

Sensor service for phones whose sensors sit behind a DSP. It reads the
accelerometer, gyroscope, compass, ambient light and proximity sensors from
the Snapdragon Sensor Core on a Qualcomm phone's ADSP, over QMI on QRTR, or
from Google's USF on the Pixel 6's always-on compute (AoC), over rpmsg, and
offers them on D-Bus. Denial takes screen rotation from it.

The sensors belong to the DSP: their buses, interrupts and power rails are
the DSP's, and Linux has no driver for them. steinerd is a client of the
sensor hub and nothing more.

## What the phone needs

- The ADSP running, with QRTR (`CONFIG_QRTR`, `CONFIG_QRTR_SMD`).
- The sensor drivers on the ADSP read their configuration from the host at
  start, over FastRPC. `hexagonrpcd -s` serves it to the sensors PD from the
  phone's stock files: `sensors/config` and `sensors/sns_reg.conf` from the
  vendor partition (`/vendor/etc/sensors/config`, `sns_reg_config`), and
  `sensors/registry` from persist (`sensors/registry/registry`). Xiaomi's
  phones also read `odm/sensors/config` from odm (`/odm/etc/sensors/config`),
  which takes Phonewave's build, [`../hexagonrpcd`](../hexagonrpcd).
  hexagonrpcd has to run from boot: drivers that found no configuration
  when the ADSP came up stay missing until the ADSP restarts. The device's
  `rootfs/` carries the unit; the files are the phone's own and are not in
  this repository.
- Where the sensor core's y axis is not the screen's top edge, the boot
  image's tail names the axis that is, in `steinerd/top`: `+x`, `-y` or
  `-x` (`+y` without the file). steinerd turns acceleration, rotation rate,
  orientation and heading into the screen's frame with it; `steinerctl raw`
  shows the core's own. To find it, stand the phone upright and read
  `steinerctl raw accel 25`: the axis near +9.8 is the one.
- Where the core passes the magnetometer on in other axes than the
  accelerometer's, `steinerd/mag-top` names the magnetometer's top axis the
  same way (`top`'s without the file). To find it, lay the phone flat with
  its top edge to magnetic north: in `steinerctl raw mag 25`, less the bias
  steinerd logs, whichever of x and y reads the larger size is the axis,
  with the sign it reads (x at -40 µT is `-x`).

`steinerctl list` shows what the core offers. If it lists only platform
sensors (`steinerctl list registry timer` answers, `accel` says none), the
ADSP came up without its configuration.

## On the Pixel 6

steinerd follows USF instead of the sensor core where the boot image's tail
has `steinerd/usf/registry`. The AoC's sensor drivers start only once the
AP loads the sensor registry into it, as the stock `SensorHal` does, and
the registry file says what to load:

```
cdt 0x36100
mlb -1
script oriole_dvt.reg
calibration /run/persist/sensors/registry/lsm6dsr_accel_fac_cal.reg
```

`cdt` and `mlb` are the board numbers the stock HAL takes from the
bootloader's device tree. Each `script` is a stock vendor `.reg`, relative
to the file and loaded in order; each `calibration` is one of the phone's
own factory calibration scripts, skipped where it is missing. steinerd
loads them every time the AoC starts, then waits for the sensor list to
settle.

The AoC's `com.google.usf` rpmsg service reaches steinerd as
`/dev/aoc-usf`: `70-steinerd-usf.rules` binds it to `rpmsg_char`, the one
device class the unit lets steinerd open. When the AoC stops, steinerd reports the sensors
gone and waits for it to come back. USF's gyroscope is calibrated already,
so there is no `gyro_cal` there; its rotation vector gives the heading's
accuracy in radians, which steinerd reports as `HeadingAccuracy`: 3 within
10 degrees, 2 within 30, 1 beyond, 0 without an estimate.

There `steinerctl list` and `raw` speak to USF. Its device takes one client
at a time, so stop steinerd first; like steinerd, they load the registry
before they ask. `list` shows every sensor the AoC offers, or those of the
types, ids or names given: `steinerctl list accel pressure`. `raw` takes the
same, starts the first match and prints its samples for 10 s; an on-change
sensor takes no rate, and the AoC runs a slower rate than a sensor's
slowest at its slowest: `steinerctl raw pressure`, `steinerctl raw accel
25`.

The barometer, step counter, pickup, double twist and significant motion
come from USF only; on a Qualcomm phone their `Has` properties stay false.
The barometer's slowest rate is once every 10 s, so steinerd runs it once a
second. USF's step counter counts from zero each time it starts and reports
after about ten steps; steinerd adds its counts up into `Steps`. Of the
AoC's two pickup sensors steinerd takes "Quick Pickup", which fires as the
phone leaves the table; "Device Pickup" came seconds late. The three event
sensors stay armed while claimed and fire again on the next event.

## Build and install

```sh
make
make check
sudo make install
sudo systemctl enable --now steinerd
```

`build-aarch64.sh` cross-builds for the phones against the workspace sysroot.

## API

System bus name `org.steinerd`, object `/org/steinerd`, interface
`org.steinerd.Sensors1`.

| Member | Type | Meaning |
|---|---|---|
| `Claim(s sensor)` | method | Starts `orientation`, `light`, `rear-light`, `rgb`, `rear-rgb`, `rear-flicker`, `proximity`, `accel`, `gyro`, `compass`, `pressure`, `steps`, `pickup`, `double-twist` or `significant-motion` for the caller |
| `Release(s sensor)` | method | Ends the caller's claim |
| `HasOrientation`, `HasLight`, `HasRearLight`, `HasRgb`, `HasRearRgb`, `HasRearFlicker`, `HasProximity`, `HasAccel`, `HasGyro`, `HasCompass`, `HasPressure`, `HasSteps`, `HasPickup`, `HasDoubleTwist`, `HasSignificantMotion` | `b` | The sensor hub offers that sensor |
| `Orientation` | `s` | The physical edge pointing up: `normal` (top edge), `bottom-up`, `left-up`, `right-up`, or `undefined` before the first reading |
| `Light` | `d` | Ambient light in lux |
| `RearLight` | `d` | Rear ambient light in lux |
| `RearLightRaw` | `d` | Raw ADC reading from the rear illuminance sample |
| `RgbRaw`, `RearRgbRaw` | `(ddd)` | Raw red, green and blue counts on supported Oplus sensors |
| `RgbWideRaw`, `RearRgbWideRaw` | `d` | Raw wide channel on the same sensors |
| `RearFlicker` | `(dd)` | Two reported frequency peaks in sensor units |
| `RearFlickerMagnitudes` | `(dd)` | Magnitude at each peak in the same order |
| `RearFlickerLevels` | `(ddd)` | Mean, maximum and minimum signal level in sensor units |
| `Rgb`, `RearRgb` | `(ddd)` | Red, green and blue irradiance in µW/cm² |
| `RgbClear`, `RearRgbClear` | `d` | Clear channel irradiance in µW/cm² |
| `RgbTemperature`, `RearRgbTemperature` | `d` | Colour temperature in kelvin |
| `RgbClearRaw`, `RearRgbClearRaw` | `d` | Raw clear channel ADC count |
| `Near` | `b` | Something is close to the screen |
| `Acceleration` | `(ddd)` | m/s²: x toward the right edge, y toward the top edge, z out of the screen; about +9.8 up at rest |
| `RotationRate` | `(ddd)` | rad/s about the same axes, counterclockwise looking down each, the bias taken off |
| `Heading` | `d` | Degrees clockwise from magnetic north that the top edge faces while the phone lies nearer flat, the back once it stands nearer upright; -1 before the first reading |
| `HeadingAccuracy` | `y` | 0 unreliable, 1 low, 2 medium, 3 high, as the magnetometer's calibration stands |
| `Pressure` | `d` | Air pressure in hPa; 0 before the first reading |
| `Steps` | `t` | Steps counted while `steps` was claimed, since steinerd started |
| `Pickup()` | signal | The phone was picked up |
| `DoubleTwist()` | signal | The wrist turned the phone away and back twice, quickly |
| `SignificantMotion()` | signal | Its holder started walking or riding; it fires again every few seconds while they keep on |

A sensor runs while any client holds a claim and stops with the last one. A
claim also ends when its client leaves the bus. Values change only while
their own sensor is claimed: an orientation claim leaves Acceleration as it
was, and an event sensor signals only while claimed. Properties announce
changes with `PropertiesChanged`.

On Snapdragon, `rear-light`, `rgb`, `rear-rgb` and `rear-flicker`
independently claim the on-change streams `ambient_light_rear`, `rgb`,
`rgb_rear` and `flicker_rear`. They never supply the screen-facing
`Light` property. Only high-accuracy samples update these channels.
Optional optical readings start at -1 and return to -1 on stop, sleep
or hub loss. Check for a valid reading after discovery.

Standard two-channel ALS and six-channel RGB samples retain their
original units. The OnePlus 9 Pro F.23 firmware uses a different layout.
After checking the data type, name, vendor and stream attributes, the
service accepts 10 to 12 values from TCS3701_RGB and TCS3408 colour
streams. It reports the instantaneous colour temperature and the five
raw counts shared by these formats. The irradiance properties stay at
-1 for these samples. The rear TCS3408 light stream can also include
a third field, an observation counter. Its separate seven-channel
flicker stream reports two peaks and signal levels. Confirm frequency
units and scaling on a reference light source before interpreting them.

Orientation comes from the accelerometer at its lowest rate. Lying flat keeps
the last orientation; a new one must hold for 300 ms, and near a diagonal the
current one wins by 15 degrees. A claim that starts the orientation returns
once the sensor's first reading is published, as iio-sensor-proxy's does, at
most 250 ms later: that reading counts at once, since the device may be held
any way after a while with the sensor off.

Each sensor runs at the lowest rate it offers, but the core streams a
physical sensor at its fastest client's rate, 100 Hz or more while the
compass runs. Acceleration and rotation rate are published at most 30 times
a second, the heading 20 times.

The gyroscope's bias comes from the core's `gyro_cal`, which tracks it while
the phone lies still; it runs with `gyro` where the core has it. The heading
comes from the core's rotation vector (`rotv`), which fuses the
accelerometer, gyroscope and magnetometer and calibrates the magnetometer
itself. The raw magnetometer is no use for a compass: the phone's own
magnets put hundreds of µT on it. Its accuracy rises once the phone has been
turned about in a figure 8. Where the core has no `rotv` (the Pixel 5a's
SM7250, whose sensor firmware never fused, and whose stock Android fused in
its own sensor HAL instead), steinerd fuses the same three sensors itself, a
Mahony filter that trusts the magnetometer only as far as its calibration
and refuses readings the phone's radios have shoved aside. Where `mag_cal`
never learns the bias either (the Pixel 5a's sends one empty event), steinerd
fits it: half a minute of turning the phone every way gives a sphere whose
centre is the bias, and the bias is kept in `/var/lib/steinerd/mag-bias` for
the next start.

Never start an on-change sensor (`steinerctl list` says which) at a rate:
the core takes it as a fatal error and the ADSP restarts, which took the
RedMagic down with it. `steinerctl raw` refuses to.

```sh
steinerctl status
steinerctl watch orientation light compass
steinerctl watch rear-light rgb rear-rgb rear-flicker
steinerctl watch steps pickup double-twist
steinerctl list accel proximity ambient_light
steinerctl raw accel 30
```

`list` and `raw` talk to the sensor core directly, without the daemon.

## License

MIT (`LICENSE`), except `src/usf.rs`, GPL-3.0-or-later
(`LICENSE.GPL-3.0`): it is derived from Nura's `oriole_usf.py`
(pixel6-mainline), the reverse-engineered USF client whose protocol it
speaks. A steinerd binary contains that file, so it is distributed under
GPL-3.0-or-later as a whole.
