# weatherd

Session D-Bus weather provider for Denial, backed by [Open-Meteo](https://open-meteo.com/).

`weatherd` owns `org.denialwm.Weather` on the user's session bus at `/org/denialwm/Weather` and implements `org.denialwm.Weather1`. It starts on demand through D-Bus activation only when the user enables weather in Settings (either automatic location via GeoClue2 or manual country + city). When disabled, it does not run and makes no network requests.

## Interface (`org.denialwm.Weather1`)

Properties (read-only, emitting `PropertiesChanged`):
- `Available` (`b`): whether a valid reading is currently held
- `TemperatureC` (`d`): current temperature in degrees Celsius (`NaN` when unavailable)
- `Condition` (`s`): one of `clear`, `partly-cloudy`, `cloudy`, `fog`, `drizzle`, `rain`, `snow`, `storm`, `unknown`
- `IsDay` (`b`): daytime vs nighttime
- `Location` (`s`): short place label (city name, or empty if unknown)
- `UpdatedAt` (`x`): Unix timestamp in seconds of the last reading (`0` when unavailable)
- `ProviderName` (`s`): `"Open-Meteo"`

Methods:
- `Configure(a{sv})`: updates `mode` (`off`, `auto`, `manual`), `country` (ISO 3166-1 alpha-2), and `city`
- `Refresh()`: requests an immediate refresh (rate-limited)

## Replacing with a custom provider

Any program that owns `org.denialwm.Weather` on the session bus and serves `/org/denialwm/Weather` (`org.denialwm.Weather1`) can replace `weatherd`. Drop a D-Bus activation file in `~/.local/share/dbus-1/services/org.denialwm.Weather.service` or run your own user service after masking `weatherd.service`.

## Build and check

```sh
make
make check
```
