# Services

Daemons and drivers that give Denial one hardware capability, grouped by that
capability. Each project directory is self-contained, with its own build,
tests, packaging and README.

| Path | Purpose | Devices |
|---|---|---|
| [`haptics/hapticd`](haptics/hapticd) | D-Bus service for evdev force-feedback and sysfs vibrators | any |
| [`radio/accessory-pair`](radio/accessory-pair) | Pairs a docked stylus or keyboard over Bluetooth silently, from the address its dock driver reports | any with such a dock driver (`erhai`) |
| [`radio/stylus-link`](radio/stylus-link) | Passes an OPP stylus' handshake, pressure and button between the touch controller and the stylus' Bluetooth link | any with an OPP touch controller (`iceland`) |
| [`clock/rtc-offset`](clock/rtc-offset) | Keeps the system clock across reboots when the RTC cannot be set | any |
| [`memory/zram-swap`](memory/zram-swap) | Compressed swap in RAM, sized from the installed memory | any |
| [`pin/phonewave-gatekeeper`](pin/phonewave-gatekeeper) | Keeps the lock PIN behind root where the hardware has no PIN provider | any |
| [`encryption/phonewave-encryption`](encryption/phonewave-encryption) | Keeps the key of the person's encrypted folders sealed with the lock PIN, and moves plain folders under it | any with ext4 `encrypt` |
| [`boot/slot-success`](boot/slot-success) | Marks the Linux slot booted successfully once the boot has proved itself, so the bootloader keeps booting it | any A/B Qualcomm |
| [`boot/ufs-boot-lpm`](boot/ufs-boot-lpm) | Keeps the UFS host out of its low-power states while booting, as stock Android init does, and restores them once booted | any UFS phone |
| [`trusty/trusty-storage`](trusty/trusty-storage) | Trusty's secure storage and trusted-app loading: its files, the UFS RPMB | any with Trusty (`oriole`) |
| [`trusty/trusty-keymaster`](trusty/trusty-keymaster) | Trusty's Keymaster at boot: its versions and the shared HMAC key auth tokens are signed with | any with Trusty (`oriole`) |
| [`wallpaper/wallpaper-depth`](wallpaper/wallpaper-depth) | Cuts the wallpaper's subject out so the lock screen clock sits behind it | any with Vulkan |
| [`wallpaper/video-wallpaper`](wallpaper/video-wallpaper) | Plays a video as the wallpaper, decoded in hardware | any with a V4L2 decoder, x86_64 PCs with VA-API |
| [`weather/weatherd`](weather/weatherd) | Session D-Bus weather provider (`org.denialwm.Weather1`) backed by Open-Meteo and GeoClue2 | any |
| [`push/pushd`](push/pushd) | UnifiedPush v2 session D-Bus distributor (`org.unifiedpush.Distributor2`, `org.denialwm.Push1`) backed by Mozilla Autopush and ntfy | any |
| [`screen/screen-record`](screen/screen-record) | Records the screen; Denial's shade starts and stops it | any with GBM and EGL |
| [`power/battery-stats`](power/battery-stats) | Books where the battery goes, per screen state, hour and build | any with a battery |
| [`power/usb-sleep-inhibit`](power/usb-sleep-inhibit) | Holds a logind sleep inhibitor while a USB data host is connected | any with a USB gadget |
| [`fingerprint/jiiov`](fingerprint/jiiov) | JIIOV JV0307 optical fingerprint | `roadstr` |
| [`fingerprint/uff`](fingerprint/uff) | OPLUS UFF (Goodix G7s) optical fingerprint | `aston` |
| [`modem/qmi-tools`](modem/qmi-tools) | Small QMI clients for cellular bring-up | `aston` |
| [`camera/braun`](camera/braun) | Finds the cameras and gives apps previews and photos, raw to JPEG in its own pipeline | any with qcom-camss |
| [`sensors/steinerd`](sensors/steinerd) | Orientation, motion, compass, light and proximity from the Snapdragon Sensor Core, or from USF on the Pixel 6's AoC | `nx809j`, `pudding`, `oriole` |
| [`sensors/hexagonrpcd`](sensors/hexagonrpcd) | Serves the ADSP's sensor drivers their configuration: linux-msm's hexagonrpcd with Phonewave's patches | `nx809j`, `pudding` |
| [`dsp/fastrpc`](dsp/fastrpc) | Qualcomm's FastRPC userspace for the CDSP (cdsprpcd), with the stock dsp partition mounted read-only for its shells | any with a CDSP and a stock dsp partition (`erhai`) |
| [`audio/sounds`](audio/sounds) | Denial's ringtones, notification sounds and alarms as code: a library for what rings, a program for deniald and Settings | any |
| [`audio/tone-decoder`](audio/tone-decoder) | Library: decodes and loops a tone file for what rings | any |
| [`audio/lpi-gate`](audio/lpi-gate) | Low-Power Island speech-gating daemon over `/dev/q6apm-lpi` with clean ALSA VA capture handoff | any with `/dev/q6apm-lpi` (`erhai`) |
| [`modem/dmail`](modem/dmail) | Modem service replacing ModemManager: SIM, registration, data, SMS | `aston`, `roadstr` |

A service that works on any device never hard-codes one. It reads
configuration or discovers hardware through standard interfaces (udev
properties, sysfs, evdev, D-Bus), and the device-specific part goes in
`devices/<codename>/rootfs/`. A service for one chip names it, and the devices
that carry it, in its README.
