# Features

What works on each device, and when someone last tried it. Read this before
bringing anything up. When a test passes or something breaks, change the row
in the same commit.

Status:

- **works**: tried on the device and it does its job.
- **partial**: works, with the gap named in Notes.
- **broken**: worked before, or should, and fails now.
- **untested**: nobody has tried it yet.
- **not started**: work is needed before it can be tried.
- **in progress**: support is being developed and is not ready to test yet.
- **none**: the device doesn't have it.
- **?**: not recorded yet.

Tested: the date, the kernel build and who tried it: *user* (in hand) or
*probe* (checked from a shell on the device).

Wake from screen off means the power key brings the screen back; gestures
that also wake it are in Notes. Video decode means the hardware decoder.

Every table has the same rows in the same order; rows only one device has come
last.

## nx809j: Nubia RedMagic 11 Pro (SM8850)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-06, devices-231, probe | The shared image on `denial` (sda13), Android keeps `userdata`; shared init_boot, whose rescue fastboot writes this slot's `boot` and `init_boot` |
| Display | works | 2026-11-09, devices-314, user | RM692H5, 60 to 144 Hz (devices-128); Denial runs it at 144 Hz. Two boots came up with a corrupted screen (devices-130, 2026-10-28); cause unknown |
| Brightness | works | 2026-11-09, devices-310, user | |
| Wake from screen off | works | 2026-11-02, devices-222, user | Power key; also double tap and the fingerprint area. The panel stays in standby and wakes in 12 to 23 ms. Beside a monitor the phone sleeps to its always-on picture without locking |
| GPU | works | 2026-12-01, devices-456, probe | Adreno 840: freedreno GLES 3.2, turnip. ACD on, every level 160 to 1200 MHz delivers its clock; the first GMU boot at probe fails and the next open brings the GPU up (linux-perpetua `devices/nx809j/gpu-acd.md`) |
| Touch | works | 2026-11-09, devices-310, user | Synaptics S3910, reporting at 240 Hz; its firmware starts at 120 Hz |
| Keys | works | 2026-11-09, devices-310, user | |
| Haptics | works | devices-130, user | AW86938, hapticd |
| Storage | works | 2026-12-21, devices-578, user | UFS. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under TrustZone KeyMint (`qcom-onekm-keymint-disk`, the SM8850 `keymaster64` OneKeyMint in kmr-wire, `keymint=qcom`; no `keymint.conf`: the OS levels stay Android's) and the lock PIN in TrustZone Gatekeeper (`goodix-gatekeeper`, wrong PINs throttled 30 s from the fifth), plus a 48-digit recovery key. File contents go through the UFS ICE v4.0.3 with the root mounted `inlinecrypt`: `fscrypt: AES-256-XTS using blk-crypto (native)`. The journal, NetworkManager's connections and state, the Bluetooth pairings, fprintd's list and dmail's store are under the same key (`protect`). A locked restart unlocked with the PIN through TrustZone at 11 s; dmail opened its store, NetworkManager and BlueZ started after it. Android Keystore keys (a banking app's login) survived the move unchanged |
| USB device | works | probe | SSH over USB |
| USB host | ? | | |
| Video out (USB-C) | works | 2026-11-09, devices-310, user | DisplayPort; the phone's screen goes off and on while the monitor stays lit |
| Display audio (USB-C) | works | 2026-12-05, devices-526, user | DisplayPort: while a display is connected it is the default output, and sound moves back to the speakers when it is unplugged. 48 kHz, 16 bit, stereo. Needs the kernel's dp-dai-link (linux-perpetua #85) and a boot image whose topology is built from `devices/nx809j/audio/topology` |
| Charging | works | devices-130, probe; 2026-11-30, devices-414, probe; 2026-12-20, devices-578, probe | The firmware charges; USB PD 9 V at about 3 A, 3.7-4.8 A into the battery while a game runs. Bypass charging: `charge_behaviour` `inhibit-charge` on qcom-battmgr-bat holds the battery (status Not charging) while the charger carries the phone; the kernel re-sends the hold while a charger is on, since the firmware drops it on a replug, and lets go under 15 %. Settings › Power › Battery and charging: Bypass now ends when the charger is pulled; Bypass for apps holds while a listed app is on screen, or another session has the seat, and stays armed across replugs; below a floor (20 %) a held battery charges 10 points and holds again. The status bar shows a plug on a cyan battery while held. Charge limit: the firmware ignores the thresholds, so the kernel holds at the end threshold itself (devices-413: on a charger, Not charging within 2 s and the battery current near 0; devices-414: the hold sends 6 power_supply events in 20 s, devices-412 and 413 about 17 a second); UPower offers 75–80 % (hwdb), its 80 % stop not yet seen. UPower's state says discharging while held |
| Battery | works | 2026-11-09, devices-317, probe | battmgr; reports what it holds when full (6670 of 7500 mAh), which Settings needs to show it |
| Wi-Fi | works | 2026-12-23, devices-612, probe | WCN7860, ath12k, on the Pad 4's firmware (WLAN.GNG.2.0-01536) with the phone's own board data; off in sleep and associated again after it |
| Bluetooth | works | 2026-11-09, devices-310, user | On the image radio-addr gives the controller its address |
| Speakers | works | 2026-11-09, devices-310, user | Through the shared UCM profile; the amplifiers run 6 dB under stock, which has speaker protection in the audio DSP. Android apps' media volume is the host's output volume, both ways, mute included (2026-11-26, Droidloom 0.1.0-49.13, probe) |
| Microphones | works | 2026-11-18, devices-393, Droidloom 0.1.0-44.1, user | The main microphone (AMIC1), in Linux and in Android apps; the decimators add 20 dB, since stock's level comes from ADSP calibration we do not run |
| Headphone jack | not started | 2026-11-09, devices-310, probe | The codec reports the jack (Headphone Jack, Mic Jack, an input device); no playback or capture route in the UCM profile. Reixo0's patches 0068 and on |
| Mobile data | works | 2026-11-09, devices-310, probe | 5G on Iliad, APN iliad; pings over the data bearer alone |
| SMS | works | 2026-11-09, devices-310, user | dmail |
| SIM contacts | works | 2026-12-23, devices-615, probe | dmail `Contacts1` on a SIM with room for 250 and 14 bytes a name: added, changed and deleted one, read back from the card after each restart of dmail |
| Calls | works | 2026-11-08, devices-304, user | Incoming over VoLTE: rings, wakes the screen and shows Calls over the lock screen; answered from it |
| Call audio | partial | 2026-11-08, devices-310, user / 2026-11-25, devices-399, probe | Two-way speech on speakers and speaker mic. After a reboot, the Voice Call profile loaded the stock Fluence echo canceller twice and returned to HiFi both times. Far-end echo on devices-399 awaits a listening test. |
| VoLTE | works | 2026-11-09, devices-310, user | dmail registers IMS on Iliad; calls ring and connect over it |
| GNSS | works | 2026-11-18, devices-393, Droidloom 0.1.0-46.3, probe | No kernel GNSS device: the modem's engine through dmail `Location1`, as on the 12R; the modem takes only the privileged client type (3). Its first cold start, sessions of 3 minutes or less, heard 1–6 satellites and made no fix. After that, beside the 12R: fix 24 s after starting, ±14 m, 19–22 satellites tracked, 10–13 used. An Android app (Droidloom's GNSS HAL) got ±7.6 m with 71 signals listed, 32 heard, 12 used. Not tried outdoors or with GeoClue |
| NFC | ? | | No NFC device on perpetua |
| Camera | partial | 2026-10-28, devices-155, user / 2026-12-29, devices-670, braun r44, probe | Raw frames through CAMSS at 30 fps; colour orders checked on a chart. braun finds all four cameras with stock Chromatix colour calibrations (AWB locus, 5-CCT CCMs, 17x13 LSC) extracted from `vendor_b`, and runs the Vulkan compute preview + multi-frame HDR photo ISP on Adreno 840 (`dmabuf=true`: 8-frame 12 MP GPU ISP in 0.22 s on main, 0.30 s on ultrawide, 0.27 s on front). Main OV50E40 4096x3072 over three C-PHY trios, focus through its DW9785 (OIS off) (user); front OV16A1Q 2304x1728 binned (Quad Bayer, under-display) (user); ultrawide OV50D40 4096x3072, a lens chip in the app (user). Auxiliary OV02F10 1600x1200 streams, not in the app. Before devices-155 a switch from the ultrawide to the main camera gave no frame about half the time (user): the stopped CSIPHY stayed out of reset. Now 12 of 12 such switches open, and main to ultrawide 6 of 6. Tuned shots await user in-hand check |
| Video decode | works | 2026-11-18, devices-393, probe | Iris with the phone's own `vpu40_2v.mbn` in the tail: H.264, HEVC, VP9 and AV1 at 1080p, HEVC and AV1 at 4K, and 10-bit HEVC and AV1 decode bit-exact against software through GStreamer's v4l2 decoders, 8 to 19 times real time. Idle, the codec suspends; on 2026-11-30 (devices-415) one suspend took a synchronous external abort in `iris_vpu_prepare_pc` and the phone reset (REMINDERS.md) |
| Rotation | works | 2026-11-09, devices-310, probe | steinerd reports the accelerometer and gyroscope live |
| Light and proximity | works | 2026-11-09, devices-310, probe | steinerd reports both live |
| Compass and gyroscope | works | 2026-11-09, devices-310, probe | steinerd reports both live |
| Fingerprint | works | 2026-11-09, devices-310, user | Goodix GUM5228 through fprintd and fingerprint-phonewave like the other phones, on the shared image: the lock PIN in the TEE's Gatekeeper and canonical secure storage, both from the package and turned on by the tail; Settings sets the PIN and adds a finger. Before: Goodix GUM5228, about 220 ms from touch to result, through fprintd and fingerprint-phonewave like the other phones; `/usr/lib/modules/<release>/fingerprint/sensor.conf` names the sensor. After an early lift, tries fail for about 5 s. The armed sensor's base-update requests get a base, as on stock |
| Suspend | works | 2026-12-17, devices-559, user, probe | s2idle (`mem_sleep_default=s2idle`), woken by RTC, power key, double tap, or fingerprint; CX (`cxsd`, 83.1%) and DDR (`0xd4`, 83.5%) sleep across 180 s with cellular modem DRX active, XO (`aosd`) does not. Fixed `qcom_geni_serial` unclocked-register reset on resume, `drivers/pci/of.c` Root Port `WAKE#` GPIO 104 storm in D3cold (55k+ IRQs -> 0), UFS `spm_lvl=5`, Kaanapali ICC BCMs (`MC4`/`SH5`, drop `ACV` and `QUP0..4` keepalive), `LLCC_ISLAND1` `res_ways`, ADSP `smp2p-sleepstate`, WCN7860 AOSS PDC (`S2J1`), `ath12k` gating `wiphy->wowlan` off on a device tree PCIe host without DRV (`suspend_drops_link`, so global `70-phone-wowlan.conf` keeps WCN7860 safely in D3cold; ACPI hosts keep WoWLAN), and `dwc3-qcom`/`ucsi` mid-sleep USB unplug. Wi-Fi (D3cold) and Bluetooth resume cleanly; ~0.21 W (~55 mA, ~0.8%/hr, `voltage_ocv` -0.17 mV over 3 min). Auto-suspend (`AllowSuspend=yes`, Denial `300 s`, `systemDefault`) ran 15+ clean cycles over 3+ hours without rebooting |
| Cooling | works | 2026-12-20, devices-578, user | Fan from the case thermistor (skin-msm-therm, read every second): levels 7, 12, 16 and 21 from 35, 39, 42 and 45 C, 2 C hysteresis, and full speed when any LLC sensor passes 90 C; pump (AWP1921) on from 70 C on the prime core and GPU sensors, off below 65 C; each CPU cluster throttles from 90 C on any of its CPU, LLC and QMX sensors. No caps from the case temperature. Endfield while charging: the case settled near 48 C at full fan, LLC 64-68 C, the game smooth |
| Denial | works | 2026-10-28, user | |
| Native apps | works | user | Settings, Sensors |
| Android apps | works | 2026-12-10, Droidloom 0.1.0-64.4, user | Droidloom from the image with the local Google apps package; the old Android storage restored with its apps. Media volume and screen brightness are the host's, both ways: an app's change moves the host's, and apps read the host's level (2026-11-26, Droidloom 0.1.0-49.15, probe). Findroid's player swipes move the host's backlight and volume; leaving the player gives the host its level back. Hardware KeyMint and Google RKP attestation work over `qcom-keymint.socket` (`keymaster64`, dual-boot safe filter) with `HybridTa` keeping existing local Keystore keys and host device identity (`Nubia/droidloom_nx809j/nx809j`) across reboots |
| Shoulder triggers | works | 2026-11-25, devices-403, user | Two AW96205 as keys: "Left shoulder trigger" BTN_TL, "Right shoulder trigger" BTN_TR, set up from the stock register files in the tail. No game mapping yet |
| RGB light | works | 2026-11-25, devices-403, user | AW22127: `rgb:trigger-left`, `rgb:trigger-right`, `rgb:fan-1` to `-4`, `rgb:logo`, `rgb:gamemode` as multicolor LEDs, with hardware patterns. No Settings page yet |
| Flashlight | works | 2026-12-11, devices-544, user | PMH0101 flash controller (`yellow:flash-0`, `white:flash-1`) via `leds-qcom-flash` with in-place torch brightness updates and Denial's quick tile + slider |

## aston: OnePlus 12R (SM8550)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-13, devices-362, user | `boot_b`; the boot log and the rescue screen show on the panel since devices-362 |
| Display | works | user | |
| Brightness | works | 2026-10-28, devices-73, user | |
| Wake from screen off | works | user | Power key; also double tap |
| GPU | works | user | Adreno 740 |
| Touch | works | user | Synaptics TouchComm |
| Keys | works | 2026-10-28, devices-73, user | |
| Haptics | works | 2026-10-28, devices-73, user | hapticd |
| Storage | works | 2026-12-20, devices-570, user | UFS. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`), sealed under TrustZone KeyMint (`qcom-qti-keymint-disk`, SM8550 `keymaster64`) and Argon2id of the lock PIN (`goodix-gatekeeper` with TEE wrong-PIN throttling, 30 s from the fifth failure), plus an optional 48-digit recovery key; resealed in place and unlocked after reboot without re-encrypting files. With the root mounted `inlinecrypt`, file contents go through the UFS ICE: `fscrypt: AES-256-XTS using blk-crypto (native)`; data written before under `blk-crypto-fallback` reads back unchanged. The journal, NetworkManager's connections and state, the Bluetooth pairings, fprintd's list and dmail's store went under the same key at the first unlock after the update (`folders.d`, `phonewave-encryption-unlocked`); on a locked restart NetworkManager and BlueZ wait for the PIN, dmail starts sealed and opens its store at the PIN, and journald writes to the encrypted journal again. SMS while locked untested live: no SIM in this phone |
| USB device | works | probe | SSH over USB |
| USB host | ? | | |
| Video out (USB-C) | none | 2026-10-21, user | |
| Charging | works | devices-61, probe | sc8517 in the kernel, SuperVOOC |
| Battery | works | 2026-10-24, probe | bq28z610 |
| Wi-Fi | works | devices-73, probe | WCN7850, ath12k; power save only while every screen is dark |
| Bluetooth | works | 2026-10-28, devices-73, user | |
| Speakers | works | 2026-11-13, devices-359, probe | 2x TFA9873, left and right checked (user, devices-42). From the move to the image (2026-11-05) to devices-359 the sound card did not start: the boot image lacked the audio topology |
| Microphones | works | 2026-11-03, devices-224, probe | Mic1 and Mic2 record through PipeWire; the stall is fixed in linux-perpetua 9ba37ef1db70 |
| Headphone jack | none | | |
| Mobile data | works | 2026-10-25, probe | dmail, carrier DNS through resolved. On the image (since 2026-11-05) the modem had no IMEI and the network refused the phone until rmtfs served the OnePlus board block: both IMEIs valid on 2026-11-14, devices-363, probe (project, PCB and RF from the kernel since devices-363); data not tried again since |
| SMS | works | 2026-10-21, user | dmail |
| Calls | works | 2026-10-21, user | Outgoing and incoming, falls back to 3G |
| Call audio | works | 2026-10-21, devices-51, user | Not tried since the microphone regression |
| VoLTE | not started | | |
| GNSS | partial | 2026-11-18, devices-363, Droidloom 0.1.0-46.3, probe | The modem's engine through dmail `Location1`, and GeoClue through dmail's NMEA socket (its demo client, with a test agent). By a window: warm fix in 5–21 s at ±100–280 m; with all assistance wiped and XTRA from dmail, 191 s at ±10 m on 11 satellites. Settings' Location page reads `Location1`. Android apps get positions through Droidloom's GNSS HAL (a test app's `gps` request, ±10 m, while dmail already had a fix; the broker took and released `Location1`). With dmail's `Satellites` and `Accuracies`, a test app's `GnssStatus` listener saw 62 signals, 36 heard, 15–16 used, L5 among them, with C/N0, elevation, azimuth and carrier frequency; fixes carry vertical and speed accuracy and `satellites=15` (Android shows satellite status only to foreground or exempted apps). Denial's GeoClue agent not tried on a phone |
| NFC | ? | | |
| Camera | partial | 2026-12-28, devices-668, user / 2026-12-29, devices-678, braun r45, probe | IMX890 main, IMX355 ultrawide, S5K3P9 front; all three now carry stock Chromatix colour calibrations (AWB locus, CCMs, 17x13 LSC from `odm_b`), and `braun` runs the Vulkan compute preview + multi-frame HDR photo ISP on Turnip Adreno 740 (`dmabuf=true`: 8-frame GPU ISP in 0.27 s on IMX890, 0.23 s on IMX355, 0.21 s on S5K3P9). Camera app (user). No 50 MP mode. Focus after the exposure has settled and averaged preview cells (braun r34, 2026-12-28): about half the preview noise on all three. On braun: an IMX890 photo with `braunctl shot`; either camera reopens at once, and the S5K3P9 opens right after the IMX890, 6 out of 6, and the IMX890 right after the IMX355 or the S5K3P9, 12 out of 12. Before devices74 a reopen within a second of a close timed out in RPMh and stopped the phone: camss dropped its camera NoC votes while the CCI kept TITAN_TOP powered. Tuned IMX355 and r45 shots await user in-hand check |
| Video decode | works | 2026-10-28, devices-73, probe | Iris: H.264, HEVC and VP9 at 1080p decode bit-exact against software, 12 to 18 times real time. VP9 logs decode errors without losing frames. AV1 is listed, not tried |
| Rotation | ? | 2026-11-14, devices-363, probe | BMI26x accelerometer through the ADSP since devices-363, which gave its SPI pins back to the sensor island; the screen's top edge is not checked yet |
| Light and proximity | works | 2026-12-27, devices-652, user | Both from the tcs3720 through hexagonrpcd and steinerd. The sensor core offers no standard ambient light, so steinerd takes the light from OnePlus's `wise_rgb`; light tested by the user, proximity answers (probe) |
| Compass and gyroscope | works | 2026-11-14, devices-363, probe | mmc56x3x magnetometer and BMI26x gyroscope through the ADSP; heading not checked against a real compass |
| Fingerprint | works | 2026-12-19, devices-570, user, probe | UFF driver through fprintd and fingerprint-phonewave like the other phones: Settings enrolls as the phone's user, behind the lock PIN (in TrustZone `goodix-gatekeeper`), and it unlocks the phone, lit by the panel through `/dev/fp_illumination`. Shares QTEE GPFS (`0x7000`) through `goodix-secure-storage` (`0x7000`, `0x2000` RPMB, `0x0b` time) alongside Gatekeeper and KeyMint. The boot image's tail names the sensor in fingerprint/sensor.conf. Needs Denial dev 1399d361 or later |
| Suspend | works | 2026-12-17, devices-568, user, probe | s2idle (`mem_sleep_default=s2idle`), woken by RTC, power key, or double tap (3/3 cycles clean, 0 failures); across a 60 s cycle with cellular modem DRX active and USB attached, APSS sleeps 60.99 s, DDR (`0xd4`) 57.08 s (93.6% of APSS sleep), CX (`cxsd`) 56.89 s (93.3%), XO (`aosd`) 54.16 s (88.8%), `adsp`/`adsp_island` 99.9%, `cdsp` 100%, and `modem` 93.9%. Fixed SM8550 ICC BCMs (`MC4`/`SH5`, drop `QUP0..2` keepalive, keep `ACV` so XBL's boot vote clears in `SLEEP_TCS`), `LLCC_ISLAND1`/`LLCC_ISLAND4` `res_ways`, ADSP `smp2p-sleepstate`, LPASS LPI pinctrl and WSA macro system sleep PM ops, `usb30_prim_gdsc`/`usb3_phy_gdsc` `PWRSTS_RET_ON`, `dwc3-qcom`/`ucsi` mid-sleep USB unplug crash, UART14 RX wake IRQ + sleep pinctrl so BT runtime-suspends, WCN7850 AOSS PDC config + stock regulator AUTO/LPM modes and `vreg_l10b_1p8` CCI `vbus-supply`, `sc8517` idle polling + sleep PM ops, and `ath12k` regulatory country restoration across D3cold resume. With `70-phone-wowlan.conf` (`wifi.wake-on-wlan=4`) and `networkmanager-denial`, WCN7850 stays associated across `s2idle` via PCIe SW DRV + MHI M3 (`CONNECTED_GLOBAL` in 1.3 ms, DHCP renew in 8.9 ms, ~100% CX/DDR/XO collapse); Bluetooth, USB, and cameras resume cleanly. Auto-suspend (`AllowSuspend=yes`, Denial `300 s`, `systemDefault`) verified with mid-sleep USB unplug |
| Cooling | ? | | |
| Denial | works | user | |
| Native apps | works | user | Calls (calls mocked), Camera, Messages, Settings |
| Android apps | works | 2026-11-08, Droidloom 0.1.0-30.8 + Denial r346, user | Droidloom; vibration through hapticd, the three cameras through braun, and app fingerprint prompts through Denial's reader and sensor mark, no Android window |

## roadstr: Motorola Edge 70 (Eliza)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-04, devices-35, probe | Stock firmware W1WR36.39-115 from `modem_b` |
| Display | works | 2026-12-20, devices-567, user; 2026-11-04, devices-34, user | 120 Hz; the bootloader's picture, then the boot animation, then Denial, without a reset. No text on the screen: no framebuffer console since devices-567 |
| Brightness | works | 2026-10-28, devices-14, user | |
| Wake from screen off | works | 2026-11-15, devices-378, user | Power key; also double tap. The panel powers off while blanked, as on stock, and the touch controller waits in gesture mode on its own supplies |
| GPU | works | user | After a GPU hang, only a hard reboot recovers |
| Touch | works | user | |
| Keys | works | 2026-10-28, devices-14, user | |
| Haptics | works | 2026-10-28, devices-14, user | hapticd |
| Storage | works | 2026-12-20, devices-567, user, probe | UFS. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under TrustZone KeyMint (`qcom-qti-keymint-disk`, Eliza `keymaster64` KeyMint v200, `keymint.conf` from the stock versions) and the lock PIN in TrustZone Gatekeeper (`goodix-gatekeeper`, through `goodix-secure-storage`), plus a 48-digit recovery key. File contents go through the UFS ICE: `fscrypt: AES-256-XTS using blk-crypto (native)`. The journal, NetworkManager's connections and state, the Bluetooth pairings, fprintd's list and dmail's store are under the same key (`protect`). On a locked restart dmail starts sealed and NetworkManager and BlueZ wait for the PIN; the PIN unlocks through TrustZone and they start, Wi-Fi rejoins, dmail opens its store and journald flushes to the encrypted journal. SMS while locked untested live: no SIM detected |
| USB device | works | probe | SSH over USB |
| USB host | ? | | |
| Video out (USB-C) | none | | |
| Charging | works | devices-12, probe | Back-temperature throttling |
| Battery | works | 2026-11-04, devices-35, probe | |
| Wi-Fi | works | 2026-11-15, devices-388, probe | WCN6750, ath11k. Joins at boot, 5180 MHz at 160 MHz HE and 2462 MHz; answers ARP and IPv6 from the LAN and takes its address from the router's announcements. Before devices-388 every broadcast and multicast frame was dropped: this firmware saves the MAC header without the security header behind it, so ath11k rebuilds that from MPDU start |
| Bluetooth | works | 2026-10-28, devices-14, user | |
| Speakers | works | 2026-11-15, devices-374, user | Two TFA9864 on the island I2S, through the shared UCM profile; the topology converts the 16-bit streams to the I2S port's 32-bit slots |
| Microphones | works | 2026-11-15, devices-388, user | The bottom DMIC1, the only one PipeWire offers |
| Headphone jack | ? | | |
| Mobile data | works | 2026-11-15, devices-370, probe | dmail on Iliad, 5G: DNS through the carrier, 10 MB at 22 Mbit/s |
| SMS | works | 2026-11-15, devices-370, user | Received |
| Calls | partial | 2026-11-15, devices-370, user | An incoming call rings with VoLTE registered; answering not checked |
| Call audio | not started | | |
| VoLTE | partial | 2026-11-15, devices-370, probe | Registers on Iliad on 5G, mobile data up beside it; no call tried yet |
| GNSS | ? | | |
| NFC | ? | | |
| Camera | partial | 2026-11-15, devices-387, user / 2026-12-29, devices-653, braun r45, probe | Main S5KGNJ 4096x3072 over three C-PHY trios, ultrawide (`s5kjn1-csiphy1`, 0.5x) and front (`s5kjn1-csiphy3`) S5KJNS 4080x3072, all three in the Camera app through braun, upright, now carrying stock Chromatix colour calibrations (AWB locus, 5-6 CCT CCMs, 3-CCT 17x13 LSC from `vendor_b`; both S5KJNS LSC grids flipped 180 deg to match Linux's unflipped `s5kjn1` readout). `braun` runs the Vulkan compute preview + multi-frame HDR photo ISP on Adreno 722 (`dmabuf=true`: 8-frame 12 MP GPU ISP in 0.39 s on main, 0.48 s on ultrawide, 1.15 s on front). The main camera focuses through its AK7377 (user, devices-386), the ultrawide through its DW9800S (user, devices-387); each motor answers only while its sensor is powered. Tuned shots await user in-hand check |
| Video decode | works | 2026-12-23, devices-582, probe | Iris (`qcom,eliza-iris`, two-pipe VPU 3.3, `vpu30_2v.mbn` from `modem_b`, video-firmware 3.4 IRIS3_2P) with VPU 3.3 ops and `bus`/`xo`/`core` resets. Through FFmpeg's v4l2m2m codecs: H.264 (4.06x real time), HEVC and VP9 at 1080p, and AV1 at 720p decode bit-exact against software, 8-bit and, except H.264, 10-bit (into P010, since `ffmpeg-denial` 9.1-7; before it clipped 8-bit NV12, unless the program asked for P010); AV1 often loses the last 3 to 15 frames of a stream, most with several decodes at once, in 9.1-6 too; the encoder makes H.264 at 1080p60 (3.94x real time) and native 1220x2712 at 60 fps (2.61x real time), and HEVC at 1080p30 (5.83x real time). Idle, both video GDSCs suspend cleanly and resume without errors; `modprobe -r qcom_iris` unloads cleanly |
| Rotation | works | 2026-11-15, devices-370, user | icm456xx accelerometer through the ADSP |
| Light and proximity | works | 2026-11-15, devices-370, user | stk3bfx through the ADSP |
| Compass and gyroscope | works | 2026-11-15, devices-370, user | icm456xx and qmc6308 through the ADSP, with gravity and rotation vectors |
| Fingerprint | works | 2026-11-05, devices-230, user | JIIOV JV0307, optical, through fprintd and fingerprint-phonewave like the other phones: Settings adds a finger and it unlocks the phone, lit by the panel through `/dev/fp_illumination`. Needs Denial dev 0f47778 or later |
| Suspend | works | 2026-12-17, devices-565, probe | s2idle (`mem_sleep_default=s2idle`), 3/3 consecutive RTC-woken `s2idle` / `systemctl suspend` cycles clean (0 failures, ~220-245 ms kernel suspend+resume overhead) with full SoC power collapse even while USB-attached: `wpss` 93-94%, `cxsd` 86-88%, `ddr` 85-88%, `aosd` 80-86%. Fixed `eliza` ICC `bcm_acv` (`ACV`), `gpucc-eliza` `LATE_SYSTEM_SLEEP_PM_OPS` (drops `mx`/`cx` votes held by `adreno_smmu` during sleep), `pinctrl-milos-lpass-lpi` `SYSTEM_SLEEP_PM_OPS`, `ath11k` `WCN6750` `ATH11K_PM_WOW` + `ath11k_ahb_pm_ops` (with `enable_irq_wake` guarded on `device_may_wakeup()`), `eliza.dtsi` `smp2p-wpss` `wlan_soc_wake` and `wlan_ep_power_save` entries so WPSS's `wlan_smp2p` thread receives power-save enter/exit, and `dwc3-qcom`/`ucsi` mid-sleep USB unplug. With `70-phone-wowlan.conf` (`wifi.wake-on-wlan=4`) and `networkmanager-denial`, WCN6750 stays associated across `s2idle` (`CONNECTED_GLOBAL` in 11.4 ms, DHCP renew in 24.6 ms); Bluetooth and USB resume cleanly; `AllowSuspend=yes` and Denial auto-suspend (`300 s`, `systemDefault`) enabled |
| Cooling | works | devices-12, probe | battmgr cooling device, checked with emulated temperatures |
| Denial | works | user | |
| Native apps | works | 2026-10-28, devices-14, user | |
| Android apps | works | user | Droidloom with its power HAL |

## iceland: OnePlus Pad 4 (SM8850)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-11, devices-337, user, probe | The shared image on `denial`; shared init_boot, whose rescue fastboot writes this slot's `boot` and `init_boot` |
| Display | works | 2026-12-09, devices-538, probe; 2026-11-12, devices-358, probe; 2026-11-11, devices-337, user, probe | NT36536, both DSI links, DSC 1.2. Taken over from the bootloader as it runs: the timing engine counts on at 120 frames a second through the kernel's start, no frame lost on two boots. Denial then runs it at 144 Hz. A first mode other than the bootloader's restarts the links cleanly (devices-357, console forced to 144 Hz). The refresh rate moves between 144, 120, 60 and 30 Hz without a modeset, in every direction, with no DSI errors (devices-538; before it every switch to or from 144 Hz froze the picture) |
| Brightness | works | 2026-10-28, devices-14, user | |
| Wake from screen off | works | 2026-11-12, devices-349, user | Power key; also double tap. The panel stays powered while blanked, as on stock, and its touch controller waits in gesture mode |
| GPU | works | user | Adreno 840 |
| Touch | works | user | |
| Keys | works | 2026-10-28, devices-14, user | |
| Haptics | none | | |
| Storage | works | 2026-12-21, devices-560, user | UFS. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under TrustZone KeyMint (`qcom-onekm-keymint-disk`, the SM8850 `keymaster64` OneKeyMint, `keymint=qcom`, as on the RedMagic) and the lock PIN in TrustZone Gatekeeper (`goodix-gatekeeper`; secure storage keeps its files in persist's `data/` and commits RPMB writes), plus a 48-digit recovery key. `qcom-onekm-keymint-selftest` passes all checks. File contents go through the UFS ICE v4.0.3 with the root mounted `inlinecrypt`: `fscrypt: AES-256-XTS using blk-crypto (native)`. NetworkManager's connections and state, the Bluetooth pairings and fprintd's list are under the same key (`protect`). A locked restart unlocked with the PIN through TrustZone at 22 s; Wi-Fi, the stylus and Android logins as before |
| USB device | works | probe; 2026-12-02, devices-465, user | SSH over USB. SuperSpeed (linux-perpetua PR 76): 5 Gbps on a long cable, about 1.1–1.6 Gbit/s through SSH, both plug orientations, after an s2idle round trip, and after a monitor without a reboot |
| USB host | works | 2026-12-05, devices-525, user, probe | A mouse, then a monitor, then the mouse again without a reboot; after a monitor, a computer on the cable gets SuperSpeed again (the USB controller is fully reset at the first attachment after a host session). A USB-C hub with a mouse and Ethernet that also powers the tablet works, and again after reconnecting it (reported by another Pad 4 owner). Not tried yet: a monitor through a dock |
| Video out (USB-C) | works | 2026-10-15, user; 2026-12-02, devices-465, user | DisplayPort; 2560×1440 at 280 Hz with USB at SuperSpeed |
| Charging | works | 2026-11-11, devices-337, user; 2026-11-03, devices-225, probe | SuperVOOC at 51–55 W on both SC8547D pumps (OnePlus 80 W adapter, 35 to 38 % in 2 min, battery connector 48 °C); 14.7 W from a 5 V wall charger; USB-PD chargers raised to 9 V at what the charger offers there, at most 3 A (2026-11-26, devices-408: 45 W charger, 8.84 V × 2.4 A, about 21 W in, battery +4.0 A at 55 %, battery connector under 33 °C; the old 1.5 A gave 13.2 W) |
| Battery | works | 2026-11-11, devices-337, user | |
| Wi-Fi | works | 2026-11-06, devices-243, user, probe | ath12k. The country set in Settings reaches the WCN7860 (`iw reg get`: phy#0 IT). Joins its saved 5180 MHz network at boot, 160 MHz EHT 2x2. The chip runs on one MAC (`qcom,no-dbs`): with DBS its scans missed 5180–5320 MHz (REMINDERS) |
| Bluetooth | works | 2026-12-21, devices-581, user, probe | A paired device connects (user). Starts at boot, scans, and comes back after five off/on cycles. Broken from devices-550 to 580: the driver ignored the WCN7860's wake requests during setup |
| Speakers | works | 2026-10-28, devices-14, user | ADSP from modem_b since devices-235: sound card up, probe |
| Microphones | works | 2026-09-30, probe | |
| Headphone jack | ? | | |
| Mobile data | none | | Wi-Fi model |
| SMS | none | | |
| Calls | none | | |
| Call audio | none | | |
| VoLTE | none | | |
| GNSS | ? | | |
| NFC | none | | |
| Camera | partial | 2026-11-11, devices-344, user, probe | Rear SmartSens C658 4160x3120 on CSIPHY4 and front D154 3264x2448 on CSIPHY5, RAW10 over four lanes. braun finds both and opens each 10 of 10 times; the Camera app shows both, untuned (user). Photos are landscape as the panel. Both send BGGR: as RGGB, orange came out blue on the rear and blue red on the front (user). Rear: text comes out upright and unmirrored; gain steps 1.5x to 6x within 4 %. Front: orientation and mirroring right (user). Not checked: rear gains of 8x and above. No focus: the rear lens actuator is not driven |
| Video decode | works | 2026-11-18, devices-392, probe | Iris (`/dev/video0`) with the tablet's own `vpu40_2v.mbn` in the tail: H.264, HEVC, VP9 and AV1 at 1080p, HEVC and AV1 at 4K, and 10-bit HEVC and AV1 decode bit-exact against software through GStreamer's v4l2 decoders (with `ffmpeg-denial` from `image/recipes` in place of Arch's ffmpeg, FFmpeg's v4l2m2m decoders do all of these bit-exact too, 10-bit included, and hand out dma-buf frames: Firefox 160 plays H.264 and HEVC, 8- and 10-bit, on Iris; VP9 and AV1 it gives to its bundled FFmpeg), 8 to 20 times real time. AV1 in MP4 through GStreamer loses its first frame: GStreamer hands the decoder the av1C box first; a raw OBU stream loses none. APV needs driver work. Idle, the codec suspends |
| Rotation | works | 2026-11-11, devices-322, user | steinerd, with the tail's `steinerd/top` naming the sensor axis at the screen's top edge |
| Light and proximity | works | 2026-11-11, devices-322, user | stk36c01; light tested by the user, proximity answers (probe) |
| Compass and gyroscope | works | 2026-11-11, devices-322, probe | steinerd: bmi3x0 accelerometer and gyroscope, ak0991x magnetometer, bu52053nvx hall |
| Fingerprint | none | | |
| Suspend | works | 2026-11-12, devices-349, user / 2027-01-01, devices-699, probe | s2idle, the default, woken by the RTC or a double tap (the touch interrupt wakes it and the screen comes on; 349). On 699 the boot tail allows suspend and Denial sleeps the tablet on its own once it is idle: 17 sleeps, 0 failures, 81 % of four untouched minutes asleep, CX, DDR and XO (`aosd`) all collapse. Wi-Fi stays connected through sleep, with the PCIe link at Gen2 as CESTA needs. What ends some sleeps after a few seconds is not known. Waking by hand, a charger, the pen and the keyboard cover are not tried on 699. `deep` returns at once from the firmware (it rebooted the tablet on devices-14): never choose it |
| Cooling | partial | 2026-11-12, devices-353, probe | Throttles on an estimate of the case, held at 45 °C by the power allocator, one clock step a cycle. Under a GPU burn and eight busy CPU threads it held 44.8 to 45.2 °C for four minutes, the GPU between 222 and 382 MHz. With the battery connector thermistor in the estimate (devices-353), charging held it over 45 °C in a game menu and the GPU at 160 MHz (user: lagging hard); devices-354 estimates from the board (40 %), subboard (40 %) and skin (20 %) thermistors, not yet tried. The XO thermistor throttles fully from 78 °C, the SoC from 105 °C. Not checked: the estimate against a thermometer on the case |
| Denial | works | 2026-11-11, devices-337, user | The published image's `denial` package (0.6.3), on the `denial` partition |
| Native apps | works | 2026-10-28, devices-14, user | |
| Android apps | works | 2026-11-12, devices-354, Droidloom 0.1.0-33.4, user | Droidloom with the Google apps package. Minimizing and restoring a game quickly, again and again, never leaves it frozen |
| Pen | partial | 2026-12-02, devices-470, probe | The Stylo Pro is an OPP stylus: the NT36536 emits a 20-byte timing block after the stylus enable (`pen_uplink`) and takes the downlink commands; stylus-link passes the block to the pen over Bluetooth and its pressure and barrel button into the pen input device. The MT5806 stylus charger (`mt5806-stylus`) probes and finds its firmware (0x20022) current; accessory-pair pairs the pen when it docks. Not checked with a pen yet: drawing, pressure, button, charging |
| Keyboard cover | works | 2026-12-02, devices-467, user | The pogo-pin keyboard: linux-perpetua oneplus-pogo-kbd on the QUP3 SE4 UART. Keys and touchpad work; the keyboard sends them only once the tablet asks for its serial number and version after its power-up frame. Backlight at `serial0-0::kbd_backlight` (0 to 100); battery and caps lock not checked |
| NPU (CDSP) | works | 2026-12-08, devices-534, probe | The CDSP boots at start from the stock `modem_b` (`cdsp.mdt`, as the ADSP), and the `fastrpc` package (not in the image yet) starts cdsprpcd with the stock shells from `dsp_b`. Upstream FastRPC's calculator, hap_example and multithreading tests pass on an unsigned process. Qualcomm's QNN HTP runtime (QAIRT 2.44, not shipped) runs FP16 and INT8 convolutions on the v81 NPU as accurately as the CPU (INT8 0.73 ms per 16-channel 3x3 layer at 720p): denial-gaming `tests/npu/qnn-conv.c` |

## tb373fu: Lenovo Idea Tab Pro (MT6897)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-11, devices-131, user, probe | Shared Phonewave image on `userdata` with shared `init_boot_b` and `boot_b` (erofs tail + AVB footer via `boot/build-boot.sh`) |
| Display | works | 2026-12-12, devices-145, user | Own mediatek-dpu, 2944x1840 at 120 Hz (preferred) and 60 Hz (`B2=0x91, B3=0x40`, wider horizontal blanking required by the NT36532 TDDI for active stylus decoding; 144 Hz cannot carry pen frames) |
| Brightness | works | devices-14, probe | 2x SGM37604A |
| Color matrix (CTM) | works | 2026-12-18, devices-572, probe | CRTC `CTM` on CCORR0: the DSI stream runs through the PQ engine chain in relay (perpetua 1f6d9d492556); deniald reports `matrix: display` and software dimming supported through it. Not seen by the user yet |
| Wake from screen off | works | 2026-12-12, devices-143, user | Power key (MT6363 SPMI PMIC wake) and power-button fingerprint unlock |
| GPU | works | 2026-12-11, devices-127, user, probe / 2026-12-16, devices-165, probe | Panthor (`arm/mali/arch11.8/mali_csffw.bin` in tail); PanVK runs on Valhall v11 through mesa-denial's patch (pkgrel 6), no environment variable |
| Touch | works | devices-43 | Fingers |
| Keys | works | devices-47 | Power and volume |
| Haptics | none | | |
| Storage | works | 2026-12-21, devices-572, user | UFS (`ufshcd-mtk`) with inline crypto (32 keyslots, raw AES-256-XTS, `max_dun_bits=64`). The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under the Beanpod KeyMint v3 disk key (`beanpod-keymint-disk`, `keymint=beanpod`; `beanpod-keymint-selftest` passes all checks) and the lock PIN in the Beanpod Gatekeeper, plus a recovery key. The root is mounted `inlinecrypt`: `fscrypt: AES-256-XTS using blk-crypto (native)`. The journal, NetworkManager's connections and state, the Bluetooth pairings and fprintd's list are under the same key (`protect`). A locked restart unlocked with the PIN through TrustZone at 22 s; Droidloom has no hardware KeyMint here, so the Beanpod OS levels touch no Android key |
| USB device | works | 2026-12-29, devices-683, probe | SuperSpeed 5 Gbps (`mtu3` + `phy-mtk-xsphy` `u3port0`); SSH over USB (`10.77.71.2`) |
| USB host | untested | 2026-12-29, devices-683, probe | `xhci-mtk` (`11200000.usb`) probes cleanly with USB 2.0 (480M) and USB 3.2 Enhanced SuperSpeed (20000M) roothubs, Type-C role switch, and 5 V OTG boost; needs physical USB peripheral and `s2idle` cable-plug tests |
| Video out (USB-C) | works | 2026-12-12, devices-157, user, probe | USB-C DP Alt Mode (`mt6375` TCPC dual-role + 5 V OTG boost via `upm6720` pass-FET, `fsa4480` SBU mux, `usb-dp-selector`, MT6897 `dp-tx@11e10000`, `OVL2_2L` + `OVL6_2L` -> `MERGE0` (`1PI_2PO`) -> `DP_INTF0` (`1T2P`) + `TVDPLL`/`MUX_DP`, ATF SMC unmute); verified 2560x1440 up to 240 Hz (4-lane HBR3 8.1 Gbps, dual-pipe above 600 MHz) in both normal and flipped cable orientations concurrently with the internal 2944x1840 at 120 Hz panel |
| Display audio (USB-C) | untested | 2026-12-29, devices-683, probe | `mt6897-dp-tx` `hdmi-codec` + AFE `HDMI`/`TDM_DPTX` + `DP Jack` + `alsa-ucm-phonewave` `HDMI` profile registered as `card 0 device 2: DisplayPort Playback`; awaits external DP monitor audio test |
| Charging | works | 2026-12-29, devices-683, probe | MT6375 MFD + TCPCI + buck charger (`i2c5`) with UPM6720 VBUS OVP pass gate (`bq25980` passive mode, `0x65` on `i2c10`, 14 V VAC OVP); negotiates 9 V / 3 A USB-PD (8.91 V x 1.42 A, ~12.6 W in, ICHG 3.15 A, CV 4.50 V); bypass charging (`charge_behaviour` `inhibit-charge`) and UPower charge limit (`ChargeThresholdSupported=true`, 75-80 %) work on cold boot |
| Battery | works | 2026-12-11, devices-131, probe | mm8013 (`current_now` sign fixed to Linux `power_supply` ABI: positive charging, negative discharging) |
| Wi-Fi | works | 2026-12-11, devices-135, user, probe | MT6637 (`mt7921-soc`) on 5 GHz (5500 MHz); connects on first attempt at boot (~24 s) and reconnects in ~0.5 s with zero `4WAY_HANDSHAKE_TIMEOUT` failures after syncing `UPDATE_STA_RECORD` (`STA_STATE_3`) on `MCU_EVENT_ACTIVATE_STA_REC` (`0x0c`). A start by cable (`androidboot.bootreason = "usb"`) leaves the Wi-Fi ROM without its firmware, as the bootloader expects offline charging; `restart-after=usb` in `phone.conf` restarts the tablet once (devices-580, init_boot 210388f, 2026-12-21, probe) |
| Bluetooth | works | 2026-12-11, devices-140, probe | MT6637 BGFSYS (`btmtksoc`) over consys EMI BEIF using LK-preloaded `connsys_bt_b`; autoloads at boot, discovers BLE/BR-EDR devices, and power-cycles cleanly while Wi-Fi is connected. A start by cable (`androidboot.bootreason = "usb"`) leaves the BGFSYS ROM without its firmware, as the bootloader expects offline charging; `restart-after=usb` in `phone.conf` restarts the tablet once (devices-580, init_boot 210388f, 2026-12-21, probe) |
| Speakers | works | 2026-12-12, devices-165, user, probe | Quad JBL AW88394 smart speaker amps (`i2c6`, `0x34`-`0x37`, stock vendor `aw883xx_acf_gyt.bin` bound to `aw88395_acf.bin`) fed by MT6897 AFE `DL0` -> `ETDM_OUT4` (4-slot 32-bit 48 kHz `DSP_B` TDM with `ETDM_IN4` cowork) through the shared `alsa-ucm-phonewave` profile (`mt6897_mt6368/tb373fu-audio`); AFE and `audio` power domain suspend to `off-0` when idle |
| Microphones | works | 2026-12-12, devices-165, probe | Dual analog MEMS mics (`AIN0` + `AIN2`, DCC bias) through MT6368 PMIC codec (`vaud18` + MT6685 `XO_BBCK5` DCXO clock) over calibrated MTKAIF P2 -> MT6897 AFE `ADDA_UL0` -> `VUL0`; independent stereo capture and full-duplex playback+capture verified through PipeWire |
| Headphone jack | not started | 2026-12-29, probe | No 3.5 mm jack; USB-C analog audio switch (`fsa4480` at `0x43`) and `mt6368-accdet` are populated on the board |
| Mobile data | none | | Wi-Fi model |
| SMS | none | | |
| Calls | none | | |
| Call audio | none | | |
| VoLTE | none | | |
| GNSS | not started | 2026-12-29, probe | Connsys GNSS (`gps@18c00000`, L1+L5 LNAs on GPIO 190/191) is present; no driver yet |
| NFC | none | 2026-12-29, probe | No NFC hardware on this tablet |
| Camera | partial | 2026-12-29, devices-683, probe | Rear `ov13b10` (`4208x3120`, GRBG, `gt9764` AF lens) and front `smartsens-cs` (`sc820cs`, `3264x2448`, BGGR) via `mtk-isp7sp` SENINF + CAMSV + `mdp_iommu` (`VMM` `CAM_VCORE` buck isolation); both capture full-width RAW10 frames and valid JPEGs through `braun` (`braunctl shot`, 60 frames in ~2.2 s, untuned); Camera app live preview not yet checked by user |
| Video decode | works | 2026-12-29, devices-683, probe | `mtk-vdec-vcp` over RV55 VCP (`mtk-vcp`), MM-IOMMU + hyp-mmu Type 2, `mtk-dvfsrc` high-OPP init lock, and HWV `IMGPLL`/`TVDPLL` votes: H.264, HEVC, VP9, and AV1 decode bit-exact (`Y_MAD=0.00000`, `UV_MAD=0.00000`) against software into uncompressed 2-plane `MM21` out of the box (up to 4096x2176; VP8 is absent from VCP firmware and returns `-EINVAL`; `clk_summary` safe) |
| Rotation | works | 2026-12-11, devices-140, probe | ICM-42607P (`spi7`) via Linux IIO and `steinerd`; reports live acceleration and `Orientation=normal` in landscape |
| Light and proximity | partial | 2026-12-11, devices-140, probe | TCS3701 (`i2c-gpio` on GPIO 171/172) reports live ambient light (lux) through `steinerd`; tablet has no physical proximity window (`Near=false`) |
| Compass and gyroscope | partial | 2026-12-11, devices-140, probe | ICM-42607P gyroscope reports live via `steinerd`; no magnetometer on AP buses |
| Fingerprint | works | 2026-12-12, devices-143, user, probe | Goodix GF3626 capacitive power-button sensor over SPI1 via Beanpod iSEE 5.10 FF-A TEE (`beanpod-daemon`, `beanpod-gatekeeper.socket`, `gf3626-resident.service`, `libfprint-phonewave` `uff` driver) with stock `super/vendor_b` TAs and `libgf_hal.so` ML weights mounted read-only in early userspace; hardware Gatekeeper PIN enroll/verify, fingerprint enrollment, and screen-off unlock verified in hand (0 IRQs/s idle) |
| Suspend | works | 2026-12-29, devices-683, user, probe | `s2idle` round-trips cleanly across repeat Denial and VT-switch cycles (both USB-attached and unplugged, 0 failures, 0 failed systemd units) and wakes via Power key (`mtk-spmi-pmic` `.irq_set_wake` + `mtk-pmic-keys` short-tap press synthesis), fingerprint (`tee-fp` + `gf3626-worker` wake IRQ), or MT6685 RTC (`rtc-mt6685`); `mtk-lpm` (`MTK_LPM`) with MCUPM MBOX 4 timesync and TF-A 40 s post-reset gate arms PSCI `CPU_SUSPEND` (`max_depth=4`, `mcupm task_sta=3`) automatically, and all 5 deep idle depths (`cpu-off`, `cluster-off`, `mcusys-off`, `system-bus`, `system-vcore`) enter and resume cleanly on all 8 cores; `mt7921-soc` WoWLAN (`70-phone-wowlan.conf`) keeps Wi-Fi associated across `s2idle` (`CONNECTED_GLOBAL` in 0.6 ms); Bluetooth (`btmtksoc`), USB (`mtu3`), cameras, and fingerprint resume cleanly |
| Cooling | works | 2026-12-12, devices-158, probe | MT6897 firmware-initialized LVTS (`lvts_mcu` + `lvts_ap`, 14 calibrated CPU/DSU/SoC thermal zones reading `30.5-33.7 C` idle) bound to `cpufreq-cpu0/4/7` and `devfreq-13000000.gpu` cooling devices (80-85 C passive, 95 C hot, 105 C critical); verified active throttling (`cdev3=4` at 89.6 C peak) and clean recovery under CPU7 load |
| Denial | works | user | |
| Native apps | works | | Settings, through panvk |
| Android apps | works | 2026-12-27, devices-659, probe | Droidloom (`0.1.0-74.22` + `droidloom-gapps-49`) starts cell `u1000` cleanly on Wayland |
| Pen | works | 2026-12-12, devices-145, user, probe | Novatek NT36532 (`NVTCapacitivePen`) with Lenovo Tab Pen Plus: hover, contact, transformed coordinates across all corners, 4096-level pressure (0-4095), transformed 2-axis tilt, and screen-off/wake resume verified live (`novatek,pen-enable-cmd = [7b 01]`, 120 Hz panel timing); pen's BLE shortcut button is separate from the digitizer |
| CPU frequency | works | 2026-12-29, devices-683, probe | mediatek-cpufreq-hw; scales down to 480-600 / 400 / 400 MHz at idle (~0.2% total CPU, ~0.77 W system draw screen off) after fixing MT6363 SPMI 1,750 Hz IRQ storm, `steinerd` 468/s socket loop, and disabling unused `vaud18`/`mt6368_vaux18` rails; PSCI deep CPUidle (`cpu-off` through `system-vcore`) active via `mtk-lpm` |
| Cover sensor | untested | 2026-12-29, devices-683, probe | `gpio-keys` `SW_LID` on GPIO 1 (`LidClosed=false` probed); needs physical folio magnet test |
| Flashlight | works | 2026-12-29, devices-683, user, probe | Rear `ocs,ocp8110` flash/torch LED (`/sys/class/leds/white:flash`) verified live |
| microSD | untested | 2026-12-29, devices-683, probe | `mmc0` (`mtk-sd` `11240000.mmc`, GPIO 33 CD) probes cleanly with 0 spurious interrupts on empty tray; needs physical microSD card insert/read/write test |
| Keyboard cover | not started | 2026-12-29, probe | Pogo-pin keyboard (`tinno,tn_keyboard` on UART3 GPIO 180/181, `hall_2` GPIO 26) is populated; out-of-tree OEM module absent from baseline kernel |

## pudding: Xiaomi 17 (SM8850)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-28, devices-667, user, probe | Shared Phonewave image on `denial` (`sda36`) beside Android (`userdata` `sda35`, slot A); `boot_b` (`boot-667.img`, `hardening=yes`, erofs tail + `stock-firmware` `OS3.0.335.0.XPCEUXM` verified, unpopulated PMD8028/PM8010-N dropped for 0 SPMI boot warnings) and shared `init_boot_b`; `persist` mounted `rw` for canonical `persist/data/` (`goodix-secure-storage`) while `persist/fingerprint/` calibration stays read-only |
| Display | works | 2026-12-28, devices-666, user, probe | Xiaomi P3 OLED (1220x2656, `panel-xiaomi-pudding-p3`), DSC 1.2, seamless VRR modes at 120, 60, 48 and 30 Hz with VRR EDID; Video Hybrid Mode (VHM) hardware always-on display (`sticky_still` GRAM self-refresh down to 1 Hz while DSI/DPU power down in `s2idle`) with generic adjustable AOD brightness in Denial Settings (`brightness: 35`, `brightness_range: [15, 412]` in `boot/tail/denial/ambient-display.json`, live-verified across `0x000f`..`0x019c`); `front-camera.json` (610, 75), `screen-corners.json` (radius 190) and `fingerprint.json` in tail from stock overlay |
| Brightness | works | 2026-11-02, devices-217, user | |
| Wake from screen off | works | 2026-12-28, devices-664, user, probe | Power key, double tap, and under-display fingerprint touch (FOD) from both screen-off and AOD; Synaptics S3910 THP stays in low-power gesture mode (`DC 0xfe=1, 0xd4=1, 0x09=1`, 48-bit `GESTURE_DATA` `0x80`/`0x83` down, `0x81` up) and hands off cleanly to active touch on wake |
| GPU | works | 2026-11-01, devices-181, user | Adreno 840: freedreno GLES 3.2, desktop GL 4.6 |
| Touch | works | 2026-12-28, devices-664, user | Synaptics S3910 with Xiaomi THP firmware (265 Hz): tracks fingers from raw capacitive frames with stabilized tap/swipe discrimination and lift-off release (`devices-662`, user), plus standard TouchComm screen-off and AOD FOD/double-tap gestures (`devices-664`, user) |
| Keys | works | 2026-11-01, devices-203, user | Power and volume down (PMIC), volume up (gpio-keys) |
| Haptics | works | 2026-11-01, devices-203, user | PMIH0108 HAP530, qcom-spmi-haptics, hapticd |
| Storage | works | 2026-12-27, devices-661, user, probe | UFS (`sda36`, 295 GB). Home (`/home/logix`) and Droidloom (`/var/lib/droidloom/users`, 37 GB) are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under TrustZone KeyMint (`qcom-onekm-keymint-disk`, SM8850 `keymaster64` OneKeyMint in kmr-wire, `keymint=qcom`; no `keymint.conf`: OS levels stay Android's; `qcom-onekm-keymint-selftest` passes) and the lock PIN in TrustZone Gatekeeper (`goodix-gatekeeper`, isolated UID `941003` beside Android's `uid 0`), plus a 48-digit recovery key. File contents go through the UFS ICE (64 keyslots) with the root mounted `inlinecrypt`: `fscrypt: AES-256-XTS using blk-crypto (native)`. Journal, NetworkManager, Bluetooth, fprintd and dmail stores are under the same key (`protect`) and held until PIN unlock on cold boot |
| USB device | works | probe | SSH over USB |
| USB host | ? | | |
| Video out (USB-C) | works | 2026-12-28, devices-666, user | An external monitor over USB-C (DisplayPort alternate mode); `mdss_dp0`, `usb_dp_qmpphy`, `wcd_usbss`, `dp-dai-link` and UCM `HDMI` (`Xiaomi-17/HiFi.conf` clears `Voice Call UCM Switch`). Sound over it not reported |
| Charging | works | 2026-12-28, devices-666, user, probe | `xiaomi_mca_charger` + `sc8585_charger` live (`read_only=0`): 9 V USB-PD buck with AICL (tested ~14.1 W on `devices-662`, raised to 2.5 A / 4.0 A FCC on `devices-666`), USB-A DCP/HVDCP (~7.8 W), freezable workqueue `s2idle` fix, hardened bypass charging (`inhibit-charge` with 15% floor) and charge limit (`charge-threshold-supported: yes` in UPower), plus standard USB-PD PPS + SC8585 2:1 direct charging behind `pps_direct=0` (live PD/PPS charger re-test pending); `devices-667` keeps the safety checks running after a failed gauge read (built, not yet run on the phone) |
| Battery | works | 2026-11-01, devices-207, user | bq27z561 fuel gauge (bq27xxx); Settings shows charge, capacity and cycles |
| Wi-Fi | works | 2026-11-01, devices-202, probe | WCN7860, ath12k; country from `/etc/conf.d/wireless-regdom` (IT: 2.4, 5 and 6 GHz). Joined a 5 GHz network on devices-198 (user) |
| Bluetooth | works | 2026-11-02, devices-220, probe | WCN7860 with Xiaomi's Brahma firmware; finds 15-17 devices nearby; this computer's adapter heard at -33 dBm and hears the phone at -24 dBm; radio-addr gives the address |
| Speakers | works | 2026-11-02, devices-217, user | Two CS35L43, top left and bottom right; stock speaker protection with the factory calibration; PipeWire |
| Microphones | works | 2026-12-27, devices-658, probe | WCD9395 over SoundWire (`swr1`/`swr2`) + `TX_CODEC_DMA_TX_3` (`Xiaomi-17.m4` + UCM `HiFi.conf`); AMIC1 (`Mic1`), AMIC4 (`Mic2`) and AMIC3 (`Mic3`) all capture live audio via PipeWire and ALSA |
| Headphone jack | none | | No 3.5 mm jack; USB-C audio only (`wcd9395-usbss`) |
| Mobile data | works | 2026-11-01, devices-203, probe | dmail at boot, IPA; Iliad 5G NSA (LTE B3 + NR leg during transfers), shown as 5G as on Android; 20 MB at 1.0 MB/s, stock Android 1.46 MB/s at the same spot |
| SMS | works | 2026-11-02, devices-217, user | dmail |
| Calls | works | 2026-12-28, devices-667, user, probe | dmail. A call with the RedMagic connected and was clear on the second try. The first one had an echo; the RedMagic's ADSP audio listener had been restarted while it rang |
| Call audio | works | 2026-12-28, devices-667, user, probe | `Xiaomi-17-voice.bin` (from `odm_a` `Mi_acdb_cal.acdb`, `TDM_SINK` rewritten to `I2S_SINK` on `PRIMARY_MI2S_RX` 48 kHz 16-bit stereo + `TX_CODEC_DMA_TX_3` AMIC1) and UCM `Voice Call` (`Earpiece` top CS35L43 at gain 13 with bottom muted, `Speaker` speakerphone, `Mic`); `callaudio.service` active; two `Voice Call` <-> `HiFi` cycles and mid-call `Earpiece` -> `Speaker` switch started both ADSP graphs and loaded stock Fluence NN (`fluence_nn_module_fvxiv.so.1` via `adsprpcd_audiopd`) cleanly with HiFi capture working afterward; heard in a real call by the user, clear |
| VoLTE | works | 2026-12-27, devices-659, probe | dmail IMS bearer up and VoLTE registered on Iliad (`222 50`) |
| GNSS | works | 2026-12-28, devices-666, Droidloom 0.1.0-74.22, user, probe | The modem's engine through dmail `Location1`: Maps in Droidloom shows the position (user), first fix 4 s after it asked. By a window, cold with predicted orbits: no fix in 137 s without a rough position, 8 s with the one dmail now gives the engine (the area of the last fix, else a city of the country), ±17 m five seconds later |
| NFC | works | 2026-12-28, devices-665/666, user, probe | ST54L on `st54j` (`i2c21` `5-0008`, IRQ gpio75, CLKREQ gpio35, reset gpio34) with stock NVM RF config intact; `neard` (`StartPollLoop("Initiator")`) activates NTAG215 Amiibo (`Type 2`, `MIFARE`, `ATQA=4400`, `SAK=00`, `UID=04BF888AB24880`), and read-only `AF_NFC` `READ` (`0x30`) reads pages `0..23` cleanly; `devices-666` silences `0xf02` RF trace flood and NCI `0x107` `RF_FIELD_INFO_NTF` (0 dmesg lines during 2 s poll) |
| Camera | works | 2026-12-28, devices-664, user, probe | All four cameras upright (`rotation = 270` rear, `90` front), focusing and switching cleanly (7/7 zero-delay lens switches) through SM8850 CAMSS/CCI, `braun` (`2026.12.28.r23-1`) and Denial Camera app (untuned): 1x main OVX9500 (4096x3072 RAW10 @ 30 fps over 3-trio C-PHY with EPD off `0x4840=0x10`, AK7316 focus, ADSP QSH AK7323 OIS via Xiaomi `ois_manager` SUID `AKMOISMANAGER001` over QRTR/QMI), 2.61x telephoto S5KJN5 (`xiaomi,pudding-s5kjn5` Sunny `0x2006`/`0x2003` tables, 4096x3072 @ 30 fps, GT9764V focus, ROHM BU24619 OIS on `cci0_i2c0@3c` with read-only `at24@54` EEPROM, `odm_a` firmware and 80 ms soft-park, plus `OisArbiter` mutual exclusion with Wide OIS on shared LSM6DSV gyro SPI; tested with fixed `bu24619.ko`, baked into `devices-665`), 0.74x ultrawide OV50M40 (fixed focus), and front OV50M40 (AW86016CSR focus) |
| Video decode | works | 2026-12-31, devices-690, Droidloom 0.1.0-75.12, probe | Iris VPU 4.0 (`vpu40_2v.mbn` from `odm_a`, `/dev/video0` + `/dev/video1`); decoded 90 frames of 720p H.264 to NV12 via `h264_v4l2m2m` and autosuspended cleanly. In Android, H.264 and HEVC play again after their end or a seek since Droidloom 75.12 (first picture after 30 to 75 ms); before, no picture came. Kernels without `media: iris: unload the firmware before it is loaded again` do not survive a fault of the video core: the next sleep hangs until the phone resets |
| Rotation | works | 2026-11-02, devices-217, user | steinerd |
| Light and proximity | works | 2026-11-01, devices-211, user | Goodix glsx light, proximity; steinerd; Sensors app |
| Compass and gyroscope | works | 2026-11-01, devices-211, user | steinerd: lsm6dsv accelerometer and gyroscope, qmc6309h magnetometer; Sensors app |
| Fingerprint | works | 2026-12-28, devices-664, user | Qualcomm 3D Sonic QFS4008 ultrasonic (`qcom,qfs4008` on `tee-fp`, `qfp-worker` + `fp_qcom_v1.elf` assembled from `modem_a.img`, `Contact=touch`, `Warm=true`, isolated user `941003` templates in `/var/lib/phonewave-fingerprint/templates`, read-only BGE calibration copy); TrustZone Gatekeeper PIN (`goodix-gatekeeper` + `goodix-secure-storage` canonical `persist/data/` + RPMB); Settings PIN setup, full enrollment, 74 ms touch-to-unlock, miss rejection, 15 ms warm retry, and screen-off / AOD FOD unlock via S3910 TouchComm gestures verified with `persist/fingerprint/` untouched |
| Suspend | works | 2026-12-28, devices-665/666, user, probe | Overnight `s2idle` (`devices-665`, 8h 52m uptime, 0 reboots): 165/165 cycles clean, 0 failures, APSS asleep 93%, CXSD collapsed 6h 08m, DDR 6h 09m, battery 93% -> 83% (~1.18%/hr with AOD at 35 and 5G DRX active); `devices-666` keeps `a600000.usb` runtime-suspended across `s2idle` with 0 `HS-PHY not in L2` and 0 `i2c-3: Transfer while suspended` warnings; PMK8850 RTC + SDAM `rtc-offset@7c` preserves wall-clock time across resets |
| Cooling | works | 2026-12-28, devices-666, probe | All 11 PMK8850 VADC thermistors + weighted `case-thermal` (`THERMAL_WEIGHTED_SENSOR`): 4-gear board throttling on `cpu-board-thermal` (43/45/47/49 C -> `cpu0`, `cpu6`, `gpu`, 36 cdev links), gentle charger-input throttling + 48 C backstops on `display-thermal`/`quiet-thermal`/`wireless-thermal`, `xo-thermal` at 78 C, `charger-thermal` 55/68/95 C, `conn-thermal` 50/60/75 C (all idle 26.7-29.3 C; sustained load curve test pending) |
| Flashlight | works | 2026-12-27, devices-658, probe | PMH0101 dual LEDs (`white:flash-1`, `yellow:flash-0`) |
| IR blaster | works | 2026-12-27, devices-658, probe | `ir-spi` on `spi0` (`/dev/lirc0`, gpio83 MOSI + gpio159 level shifter); `ir-ctl` raw/NEC TX succeeds |
| Denial | works | 2026-11-01, user | |
| Native apps | works | 2026-11-01, user | Settings joins Wi-Fi |
| Android apps | works | 2026-12-28, devices-664, Droidloom 0.1.0-74.22, probe | Droidloom (`0.1.0-74.22` + `droidloom-gapps-49`) starts cell `u1000` cleanly on Wayland with native Adreno 840 DRM (`/dev/dri/renderD128`), Iris V4L2 decoder (`/dev/video15`) and encoder (`/dev/video16`), InputFlinger, notifications, media and clipboard connected |
| NPU (CDSP) | works | 2026-12-28, devices-662, probe | CDSP (`remoteproc3`) boots cleanly at start from `modem_b` (`cdsp.mdt`, `CDSP.HT.3.2-00895-KAANAPALI-1`, pinned in `stock-firmware.sha256`), exposing `/dev/fastrpc-cdsp`, `/dev/fastrpc-cdsp-secure` and all 10 `compute-cb` IOMMU groups; `fastrpc-dsp-partition.service` mounts `dsp_b` (identical to `dsp_a`) read-only at `/run/dsp/cdsp` with matching Hexagon v81 `fastrpc_shell_3` and `fastrpc_shell_unsigned_3`, and `fastrpc` (`1.0.9.r8-1`) runs `cdsprpcd` with `fastrpc` group access on `/dev/fastrpc-cdsp` and `/dev/dma_heap/system`. Upstream FastRPC's `calculator`, `hap_example` and `multithreading` tests pass 3/3 on an unsigned process; Qualcomm QNN HTP (QAIRT 2.44) runs INT8 (`720x1280` 8-layer dmabuf burst in 1.501 ms / 11,319 GMAC/s, mean 0.450 steps vs CPU 0.449) and FP16 (`256x256` in 1.944 ms / 77.7 GMAC/s, 0/1,048,576 beyond tolerance) convolutions on the v81 NPU (`denial-gaming` `tests/npu/qnn-conv.c`) |

## erhai: OnePlus Pad 3 (SM8750)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-17, devices-71, user, probe | The shared image on `userdata`; shared init_boot, whose rescue fastboot writes this slot's `boot` and `init_boot` |
| Display | works | 2026-12-03, devices-145, user, probe | Bonded dual XN242, both DSI links, DSC 1.2, 30–144 Hz over the quad-pipe path; bootloader stream taken over seamlessly. Stepped hardware AVR/VRR via DPU `INTF_AVR_*` (`avr_step_lines=vtotal`) + DSI `AVR_SUPPORT_ENABLE` (`vrr_capable=1`) + EDID 1.4 (`0xFD` Display Range Limits 30–144 Hz): Denial scales live refresh (120→60→30→120 Hz) and idle floor to 30 Hz (`from_edid=true`), saving ~1 W+ at fixed brightness with 0 underruns and intact NT36536 touch/pen sync; NT36536 CABC (`off`/`ui`/`still`/`moving`) exposed via panel debugfs (modulates KTZ8868 `PWM2DIG` 2047→1926, ~150 mW saved in `moving`) |
| Brightness | works | 2026-11-17, devices-71, user | KTZ8868 backlight |
| Wake from screen off | works | 2026-11-17, devices-71, user | Power key |
| GPU | works | 2026-11-17, devices-71, user, probe | Adreno 830 (Turnip) |
| Touch | works | 2026-11-17, devices-71, user | NT36536 on SPI4, the in-tree Novatek driver |
| Keys | works | 2026-11-17, devices-71, user | |
| Haptics | none | | No vibration motor: the PMIH0108's HAP530 is disabled in every erhai device tree |
| Storage | works | 2026-12-20, boot-163, user | UFS. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`), sealed under TrustZone KeyMint (`qcom-qti-keymint-disk`, SM8750 `keymaster64`, `keymint.conf` from the stock versions) and the lock PIN in TrustZone Gatekeeper (`goodix-gatekeeper`, through `goodix-secure-storage`), plus a recovery key; `qcom-qti-keymint-selftest` passes. A migrated folder read back unchanged after a locked reboot and PIN unlock, with NetworkManager held until the PIN. File contents go through the UFS ICE (v4.0.3): `fscrypt: AES-256-XTS using blk-crypto (native)`. An install from before the image made the root with `encrypt,stable_inodes` and `inlinecrypt` needs both first |
| USB device | works | 2026-11-17, devices-71, probe | SSH over USB, 10.77.71.2. Data over Type-C while SuperVOOC holds D+/D- (the wcd939x mux): untested |
| USB host | works | 2026-12-08, devices-151, user, probe | dwc3 role-switches to host on a UFP connect (a Wooting Two HE keyboard enumerates at full speed, its keyboard and mouse interfaces register as input devices) and back to device when a host is plugged in; OTG VBUS control (`qcom_battmgr`, linux-perpetua #98) powers bus-powered USB-C hubs and 5 Gbps SuperSpeed hub devices (GbE, storage, HID, USB audio) over USB3+DP docks |
| Video out (USB-C) | works | 2026-12-08, devices-151, user, probe | DisplayPort over Type-C, including simultaneous USB 3.1 + 2-lane DP (Pin Assignment D) and PD fast charging on wall-powered DRP docks (Anker 575), cold-boot and hot-replug without bootloader DSC takeover underruns (linux-perpetua #98) |
| Display audio (USB-C) | works | 2026-12-08, devices-151, user | DisplayPort: while a display is connected it is available as the External display output, and sound moves back to the speakers when it is unplugged. 48 kHz, 16 bit, stereo. Needs the kernel's dp-dai-link (linux-perpetua #98) and a boot image whose topology is built from `devices/erhai/audio/topology` |
| Charging | works | 2026-12-03, devices-141, user, probe | 80 W SuperVOOC (sc8547_svooc, the stock charge strategy), 9 V / 3 A (~26 W) USB-PD via qcom_battmgr, and the pogo dock's stylus charger (cps8601) |
| Battery | works | 2026-11-17, devices-71, user, probe | qcom_battmgr over pmic_glink, the data from the stock charger firmware |
| Wi-Fi | works | 2026-11-17, devices-71, user, probe | WCN7860, ath12k |
| Bluetooth | works | 2026-11-17, devices-71, user | WCN7860, hci_qca; the docked accessories pair by accessory-pair |
| Speakers | works | 2026-11-17, devices-71, user | Six AW88261 over the stock TDM back end; the ADSP's MFC mixes the channels |
| Microphones | works | 2026-11-17, devices-71, user | WCD9395: the main mic, the DMIC endfire pair, the digital mic, the USB-C headset's mic |
| Always-on speech gating (LPI) | works | 2026-12-08, devices-157, user, probe | `services/audio/lpi-gate` over `/dev/q6apm-lpi` (linux-perpetua #99) on WCD9395 AMIC5 (`VA_CODEC_DMA_TX_0`, 16 kHz mono): runs Qualcomm `QC_ACD` + stock `speech.eai` in LPASS Island SW-AAD mode, wakes `s2idle` on speech (`adsp_island` 99.8%, `cxsd`/`ddr` 99.2%, ~0.23%/hr drain), and hands off `MultiMedia5` (`plughw:0,4`) to downstream wakeword/ASR clients. Requires the unit's own stock ACDB blobs (`acd_open.bin`, `acd_cfg.bin`) and `speech.eai` copied into `/var/lib/lpi-gate` by hand (no package installs them) |
| Headphone jack | works | 2026-11-17, devices-71, user | USB-C analog (the WCD9395's HPH); no 3.5 mm |
| Mobile data | none | | Wi-Fi model |
| SMS | none | | |
| Calls | none | | |
| Call audio | none | | |
| VoLTE | none | | |
| GNSS | ? | | |
| NFC | none | | |
| Camera | works | 2026-11-17, devices-71, user, probe | Rear SmartSens C658 on CSIPHY4 (autofocus driven, GT9772) and front D154 on CSIPHY5, both turned upright |
| Video decode | works | 2026-11-22, devices-73, probe | Iris (`/dev/video0`) with the tablet's own `vpu35_4v.mbn` in the tail: H.264, HEVC, VP9 and AV1 at 1080p and 10-bit HEVC decode bit-exact against software through FFmpeg's v4l2m2m decoders (`ffmpeg-denial` 9.1), 12 to 15 times real time; Firefox 160 plays 1080p60 H.264 and HEVC on Iris with hardware WebRender, 0 and 1 of 718 frames dropped. The encoder (`/dev/video1`) makes H.264 and HEVC at 1080p; through FFmpeg it hangs at 1440p and crashes at 4K. Idle, the codec suspends |
| Rotation | works | 2026-11-17, devices-71, user | steinerd; the tail's `steinerd/top` `+x` (derived from the stock ORIENTATION_270), confirmed by rotating the tablet |
| Light and proximity | works | 2026-11-17, devices-71, user | stk3b6x |
| Compass and gyroscope | works | 2026-11-17, devices-71, user, probe | steinerd: bmi3x0, mxg4300, bu52053nvx hall |
| Fingerprint | none | | |
| Suspend | works | 2026-12-03, devices-145, user, probe | s2idle enabled (`s2idle`), round trips reliably with 99.9%+ CX collapse & DDR (`0xd4`) low-power residency, UFS `spm_lvl=5`, WCN7860 stock AUTO/LPM rails + automatic WLAN power-off in D3cold (`pci_host_common_d3cold_possible` endpoint-only wakeup fix), `clk-rpmh` active-only sleep vote fix, and `steinerd` `PrepareForSleep` sensor pause (0 `adsp_island` wakeups). Steady-state unplugged drain ~0.23%/hr (`voltage_ocv` -0.30 mV over 10 min with Keyboard + Stylo 2 docked) |
| Cooling | works | 2026-11-17, devices-71, user | The image's user-space thermal governor |
| Denial | works | 2026-11-17, devices-71, user | The published image's `denial` package, on `userdata` |
| Native apps | works | 2026-11-17, devices-71, user | |
| Android apps | works | 2026-11-17, devices-71, user | Droidloom |
| Pen | works | 2026-11-17, devices-71, user | The NT36536's pen; the 144 Hz pen mode is not in the panel's firmware |
| Keyboard cover | works | 2026-11-17, devices-71, user | The pogo-pin keyboard; the top row mapped over Bluetooth |

## oriole: Google Pixel 6 (gs101)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-18, perpetua 54b11399ccc0, user, probe | The shared image on `userdata`; `boot_b` carries the shared early userspace as its ramdisk (no init_boot partition), the modules' tail after it |
| Display | works | 2026-11-16, oriole branch, user | exynosdrm takes over from the bootloader, 1080x2400 at 60 and 90 Hz |
| Brightness | works | 2026-11-16, oriole branch, probe | Panel backlight 0-2047 |
| Wake from screen off | ? | | Blanking works; the power key not tried |
| GPU | works | 2026-11-16, oriole branch, user | Panfrost; Mali-G78 entry in mesa-denial |
| Touch | works | 2026-11-16, oriole branch, user | STM FTS5 on SPI |
| Keys | untested | | gpio-keys registers |
| Haptics | works | 2026-11-21, devices-31, user | CS40L25A on cs40l25, its DSP firmware and wavetable from the tail; hapticd plays timed vibrations and the stored tick, click, heavy-click and texture-tick (the tail's hapticd/config.json, stock's mapping). Denial's taps are still timed 15 ms vibrations, weak on this motor, until it asks for the stored effects |
| Storage | works | 2026-11-16, oriole branch, probe | UFS |
| USB device | works | 2026-11-17, oriole branch, probe | ECM networking |
| USB host | not started | | |
| Video out (USB-C) | ? | | |
| Charging | partial | 2026-11-15, oriole branch, probe | Default USB 500 mA and USB-PD 9 V; the 9 V rate not measured |
| Battery | works | 2026-11-15, oriole branch, probe | max17042 |
| Wi-Fi | partial | 2026-11-17, oriole 55bb88f0, probe | BCM4389 on brcmfmac: WPA2 and WPA3 on 2.4 and 5 GHz, 80 to 170 Mbit/s; US only so far, no 6 GHz |
| Bluetooth | not started | | |
| Speakers | works | 2026-11-27, devices-903 + oriole-aoc, user | Two CS35L41 on the AoC's TDM_0, the earpiece (top, left) and the loudspeaker (bottom, right); stock speaker protection with the factory calibration and stock levels, set up by the tail's oriole-speakers; PipeWire through the shared UCM profile. The earpiece alone as an Earpiece device, as stock's handset path (2026-11-28, user) |
| Microphones | works | 2026-11-27, devices-903 + oriole-aoc, user | The three PDM mics through the AoC, as stock records them: spatial module (stereo), DC blocker, 22 dB record gain; PipeWire through the shared UCM profile |
| Headphone jack | none | | |
| Mobile data | works | 2026-12-05, linux-perpetua#92, probe | dmail over SIT on the shannon driver: Verizon LTE, IPv4 and IPv6 on cid 2 (cid 1 is the IMS PDN), DNS through resolved, 51/4.9 Mbit/s |
| SMS | works | 2026-12-05, linux-perpetua#92, user | Sent and received over IMS on Verizon; over SIT where the network has circuit-switched service (not tried). MMS: a picture received and shown on Verizon (2026-12-07, user); sending MMS not done |
| Calls | works | 2026-12-06, linux-perpetua#92, user | Outgoing and incoming over VoLTE on Verizon, DTMF, hold and resume; their audio is the Call audio row |
| Call audio | works | 2026-12-06, linux-perpetua#91 and its speaker feedback series, user | The AoC carries the call with stock's speech processing and tunings: earpiece and loudspeaker, no echo on either (the amplifiers' feedback reaches its echo canceller), the volume keys step its 7 levels. Bluetooth and wired headsets not done |
| VoLTE | works | 2026-12-06, linux-perpetua#92, user | The modem's IMS stack registers on Verizon about a second after its PDN, and carries the calls; APN "ims" for any SIM unless dmail's carriers.toml says otherwise |
| GNSS | works | 2026-12-07, linux-perpetua#95 (BCM47765 driver), user | The Broadcom BCM47765 through dmail `Location1`, not the modem: dmail boots it (2.4 s) and runs its on-chip engine. By a window, cold start: first fix in 142 s at ±36 m, ±13 m a few seconds later, 5 satellites used of 9 heard (GPS L1 and L5, GLONASS), a fix every second. GeoClue through dmail's NMEA socket: its demo client (with the demo agent) started the session and got GPS fixes (first in 95 s by the window); GeoClue reports ±3 m from HDOP where dmail says ±48 m. The session ends once GeoClue lets go. Every start is a cold start (no assistance, no saved state). Android apps and outdoors not tried |
| NFC | not started | | |
| Camera | not started | | |
| Video decode | not started | | |
| Rotation | works | 2026-11-26, devices-44 + oriole-aoc, user | steinerd on USF (the AoC): portrait and landscape followed |
| Light and proximity | works | 2026-11-26, devices-44 + oriole-aoc, user | steinerd on USF: TMD3719 light (lux) and proximity, near when covered |
| Compass and gyroscope | works | 2026-11-26, devices-44 + oriole-aoc, probe | steinerd on USF: LSM6DSR gyroscope, heading from the AoC's rotation vector; factory calibration from persist |
| Barometer, steps and motion gestures | works | 2026-11-27, devices-45 + oriole-aoc, user | steinerd on USF: ICP10101 pressure (986 hPa indoors), the AoC's step counter, pickup, double twist and significant motion as D-Bus signals |
| Fingerprint | works | 2026-11-20, devices-26, user | Goodix G6 under the display, driven by Trusty's g6.app through tee-fp (linux-perpetua#57); enroll, unlock from a dark screen, other fingers rejected; the panel lights the circle while it scans. The PIN is kept in Trusty's Gatekeeper |
| Suspend | not started | | |
| Cooling | works | 2026-11-16, oriole branch, probe | TMU zones for the CPU clusters and the GPU; throttling tried with emulated temperatures |
| Denial | works | 2026-11-18, perpetua 54b11399ccc0, user | The image's setup, then the home screen; the CPUs at full speed with linux-perpetua#43 |
| Native apps | partial | 2026-11-16, oriole branch, user | Settings and Welcome open; laggy |
| Android apps | works | 2026-12-27, devices-659, probe | Droidloom (`0.1.0-74.22` + `droidloom-gapps-49`) starts cell `u1000` cleanly on Wayland |
| CPU frequency | works | 2026-11-15, oriole branch, probe | cpufreq-dt, schedutil |

## barbet: Google Pixel 5a (SM7250)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-21, perpetua 328f3b32e09b, probe / 2026-12-26, 7.4.0-devices76, probe / 2026-12-26, 7.4.0-devices79, user | `boot_b`; UFS root, systemd running with no failed units. Linux 7.4 (perpetua/v7.4 with linux-perpetua#261, #291, #294, #295 and #307) RAM-booted to a running system with no failed units; its modules were mounted from the image after boot, since a RAM boot finds no tail Flashed on 2026-12-26: 7.4.0-devices79 (perpetua/v7.4 with the barbet pull requests up to linux-perpetua#340) to `boot_b`; the slot is marked successful and no unit fails. |
| Display | works | 2026-11-21, perpetua 328f3b32e09b, user | Samsung SOFEF01, 1080x2400 at 60 Hz; the panel lights on a power-button wake and Denial appears |
| Brightness | works | 2026-12-03, 7.3.0+, user / 2026-12-18, 7.3.7-devices50, probe | The DSI backlight (0-1023); automatic brightness follows the light sensor |
| Wake from screen off | works | 2026-12-23, 7.3.10-devices71, user | Power key, also from idle suspend: the panel blanks after the 30 s DPMS timeout and the phone suspends |
| GPU | partial | 2026-12-23, 7.3.10-devices73, user / 2026-12-25, boot-81 RAM images, probe | Adreno 620 with the GMU firmware and the LLCC (system cache) slices. Mesa's A620 entry has two wrong values (mesa/mesa#17406): a 96-vec4 register file where the hardware has 64, so ir3 runs shaders of 33 to 48 registers as 128-thread waves that hang the GPU, and 128 * 16 fibers per SP, so spilling shaders write past their private memory. Both were shown on the phone with a compute test, and Turnip with the fix passed it. The image's mesa-denial carries the fix once phonewave#135 lands. The mosaic text Denial showed on 2026-12-23 was with its Vulkan renderer; whether it was the same fault is not tested |
| Touch | works | 2026-11-21, perpetua 328f3b32e09b, user | ST FTS over SPI |
| Keys | works | 2026-11-17, 7.3.0+ #10, probe | Power and volume |
| Haptics | works | 2026-12-18, 7.3.7-devices50, probe / 2026-12-25, linux-perpetua#314, probe / 2026-12-25, linux-perpetua#314, user | TI DRV2624: `drv2624:haptics` registers force feedback and hapticd runs on it. The phone's accelerometer sees a 3 s rumble (z-axis spread 0.007 m/s² at rest, 0.80 with the reset closed-loop settings); with linux-perpetua#314, which drives the LRA in open loop at 155 Hz as stock does, 1.35. A person felt the rumble, much stronger than before #314 |
| Storage | works | 2026-11-21, perpetua 328f3b32e09b, probe | UFS |
| USB device | works | 2026-11-21, perpetua 328f3b32e09b, probe / 2026-12-26, linux-perpetua#340, user | USB NCM networking, high speed Unplugging is seen with linux-perpetua#340 (the flattened dwc3 glue): within a second the UDC reads `not attached` and `usb0` loses carrier, and a replug comes back configured. Before, the legacy glue held the VBUS override on, so an unplug was never seen. |
| USB host | works | 2026-12-25, boot-81 RAM images, user / 2026-12-26, 7.4.0-devices79, user | The port switches to host and powers VBUS: a USB-C flash drive enumerated at high speed (480 Mb/s) and read 200 MB at 28 MB/s. A wired Xbox One controller through a USB-A OTG adapter came up on `xpad` (buttons, both sticks, D-pad); the first insertion showed nothing on CC, and a reinsertion attached. SuperSpeed not tested On the flashed 7.4 image with linux-perpetua#340 the USB-C flash drive enumerated again. |
| Video out (USB-C) | none | | The Pixel 5a has no DisplayPort alternate mode |
| Charging | works | 2026-11-21, perpetua 328f3b32e09b, probe / 2026-12-25, linux-perpetua#315, user | USB powered; the battery reported full at 100 %. With linux-perpetua#315 the charger picks the input limit itself (AICL): on a laptop's USB-C charger it rose to 1.6 A under load; on a computer's USB data port it read 500 mA (2026-12-26, 7.4.0-devices76, probe) |
| Battery | partial | 2026-11-17, 7.3.0+ #10, probe / 2026-12-24, linux-perpetua#299, probe / 2026-12-25, linux-perpetua#305 and #313, probe | Voltage-derived estimate, 4.43 V; no coulomb counter. Temperature from the battery thermistor with linux-perpetua#299: 23.3 C at boot beside a 23.5 C USB-C thermistor, rising slowly under load. With linux-perpetua#305 the battery also reports its charge, so UPower shows 20.1 Wh, 0.83 W and 24.3 h to empty instead of 0 Wh with no estimate; how steady the estimate is over a discharge is untested. With linux-perpetua#313 the charger reports its own status changes (Charging, Full, Not charging) about 1.5 s after a charge request and within 20 s otherwise; before, only a plug or unplug raised an event (2026-12-25, probe). A person plugged and unplugged a laptop charger: each change raised an event within 10 ms, and a second 1.5 s later with Charging or Discharging (2026-12-25, user) |
| Wi-Fi | works | 2026-11-21, perpetua 328f3b32e09b, probe | WCN3990 behind the modem; `wlan0` DHCP and SSH |
| Bluetooth | works | 2026-12-23, 7.3.10-devices73, probe / 2026-12-26, 7.4.0-devices79, user | WCN3990 on hci_qca, `qcom,no-deep-sleep` (linux-perpetua#110). The adapter should come up on the factory address the bootloader passes. phonewave#101 (open) sets the controller up again with its firmware before bluetoothd reads it; without it, it sometimes kept the NVM's placeholder, 00:00:00:00:5A:AD, and pairings split between the two. On 2026-12-25 the flashed boot-81 came up on the placeholder even with that re-bind: btqca only takes `local-bd-address` when the controller reports its NVM's address, and this one reports the ROM default; and the boot-time setup without firmware skipped the check. With linux-perpetua#312 six of six RAM boots came up on the factory address, three of them without the re-bind. Without deep sleep the controller holds XO, so AOSS never sleeps while Bluetooth is on; `bluetooth-suspend=idle-off` turns it off across suspend when nothing is connected (phonewave#98). A person paired a Bluetooth LE mouse, which then moved the pointer and clicked (2026-12-25, user). On 7.4 with linux-perpetua#261 (deep sleep, woken by an RXD pulse) a scan found 11 devices before and after a suspend, and AOSS slept during it (see Suspend). On 7.4 Bluetooth is built as modules (linux-perpetua#333), and with linux-perpetua#339 (the GENI UART tells the serial core its CTS flow control is automatic) the controller answered 500 of 500 wakes from deep sleep (probe). On the flashed image a person used a Bluetooth mouse with no lag after idle and a speaker (Logitech X300): A2DP for 60 s, playback after idle, the HFP microphone, and 18 bursts after 20 to 40 s of idle all played. |
| Speakers | works | 2026-12-18, 7.3.7-devices50, probe | TAS2562 on QUIN TDM, `hw:0,1`, through PipeWire; the boot starts the ADSP. A 1 kHz tone plays and the microphone hears it |
| Microphones | works | 2026-12-18, 7.3.7-devices50, probe / 2026-12-27, 7.4.0-devices79, user | RT5514P on PRI TDM, 32 kHz mono `hw:0,0`, real audio through PipeWire. The UCM sets ADC1 to +24 dB (phonewave#73): noise floor -67.6 dBFS, a 1 kHz tone from the speaker -54.3 dBFS. An 8 s voice note recorded with `pw-record` and played back on the speakers was clear by ear, a little quiet; speech peaked at -11 dBFS |
| Headphone jack | partial | 2026-12-23, 7.3.10-devices73 with linux-perpetua#204 and #269, probe | WCD9380 on the RX/TX macros (linux-perpetua#204). A plug is detected as headphones; with no US/EU switch the codec no longer drops a plug it judges GND/MIC swapped (linux-perpetua#269). A 1 kHz tone played through `RX_CODEC_DMA_RX_0` routed by hand. A tone was heard from the jack. The UCM Headphones device is phonewave#121; the headset microphone and buttons are untested |
| Mobile data | works | 2026-12-23, 7.3.10-devices73, probe | Vodafone AU (505-03). The network refuses IPv4, so dmail opens an IPv6 session (phonewave#108, open) and clat gives IPv4 over it (phonewave#109, open). It carried a router's internet through CellBridge: the router behind it reached GitHub |
| SMS | partial | 2026-12-23, 7.3.10-devices73, user | A text arrived (notified); opening Messages then showed a blank screen, Denial's GPU fault (see Denial). Reading and sending untested |
| Calls | partial | 2026-12-23, 7.3.10-devices73, user | An incoming VoLTE call rang and was answered from the notification. Outgoing calls untested. Denial's GPU fault (see GPU) can leave the screen blank so the call screen never shows |
| Call audio | partial | 2026-12-23, 7.3.10-devices73 with linux-perpetua#274, user | Two-way on the loudspeaker through q6voice (VoiceMMode1) and the UCM Voice Call profile (phonewave#110); callaudio switches to it. The kernel half is in perpetua/v7.3 (linux-perpetua#274) and in the boot-80 image (7.3.10-devices74), not yet tested on a call there. No earpiece yet; headphones, volume and mute untested |
| VoLTE | works | 2026-12-23, 7.3.10-devices73, probe | dmail registers IMS with the `[ims]` section of barbet's device.toml (phonewave#110): `VoLTE: registered`, again after a reboot. Australia has no 3G, so calls need it |
| GNSS | works | 2026-12-09, dmail barbet/gnss, probe | The modem's engine through dmail `Location1`. The SM7250 turns the privileged client type (3) down and takes the framework one (1), which dmail now retries as; it also reports its engine lock as a bitmask in TLV 0x12. Indoors, cold start: first fix after 243 s, then ±12 m on 6 satellites used of 12 tracked. GeoClue and Droidloom's GNSS HAL untried |
| NFC | partial | 2026-12-24, linux-perpetua#294, probe / 2026-12-25, linux-perpetua#294, probe / 2026-12-26, 7.4.0-devices78, user | ST54J through a new NCI driver: powers on and off after idle, and NCI 2.0 initialisation completes. With the driver sending stock's `NFCC_CONFIG_CONTROL` and ST's proprietary settings, a contactless bank card placed by a person was detected in 8 of 8 polls. Reading a tag's data (ISO-DEP, neard) is not tested On 7.4 a bank card placed by a person was detected again. |
| Camera | partial | 2026-12-14, linux-perpetua#74, probe / 2026-12-23, 7.3.10-devices73, user / 2026-12-24, linux-perpetua#295, probe / 2026-12-25, phonewave#128 and linux-perpetua#306, probe / 2026-12-26, 7.4.0-devices78, user | IMX363 main camera previews and shoots 4032x3024 through braun; the IMX481 ultrawide stopped after 0 to 45 frames because CAMSS voted no memory bandwidth, and with linux-perpetua#295 it previews 60 frames in 14 of 14 tries (probe); IMX355 front camera fails on I2C (believed faulty hardware). With braun's IMX363 and IMX481 gain profiles (phonewave#77) auto exposure raises the gain in dim light. Colour and lens shading for both back cameras come from the stock tuning (phonewave#128): corner fall-off gone, a grey card about 0.03 off the light locus at 3300 K. The IMX363 focus lens moves with linux-perpetua#306 (LC898129 and its coil supply); braun's sweep needs phonewave#129 to measure after auto exposure settles; with both, a person shot a box at 15 cm and a far scene and the lens settled near and far (2026-12-25, user). Two captures after a braun restart ended in kernel memory corruption (camera data in page tables, linux-perpetua#295 comments); a candidate fix is the draft linux-perpetua#307 On 7.4 a person found both back cameras smooth in preview and reopened them quickly four to five times, with no bandwidth vote left at idle (linux-perpetua#295); with linux-perpetua#307, 8 braun restarts and 48 captures gave no kernel errors. The ultrawide preview looked grainy because braun read one cell in sixteen; phonewave#145 averages them. Low-light photos show hot-pixel specks and a purple cast in the dark (phonewave#146, draft); softness at 100 % is phonewave#136. |
| Flashlight | works | 2026-11-17, 7.3.0+, probe / 2026-12-18, 7.3.7-devices50, probe | The PM8150L flash LED, `white:flash`, which the phone session's udev rule hands to the user |
| Video decode | works | 2026-12-28, 7.4.0 with linux-perpetua#378, probe | Venus (IRIS1, `qcom,sm7250-venus`) with the phone's own firmware (phonewave#166): H.264 and HEVC at 1080p, and VP8 and VP9 at 360p and 1080p, decode bit-exact against software through FFmpeg's v4l2m2m decoders, also with 4 frames reordered. MPEG-2 needs linux-perpetua#402; with it, 176x144 to 1080p decode within IDCT rounding of software (61 dB or better). The encoder needs linux-perpetua#396; with it, H.264 and HEVC encode at up to 1080p (RAM boot, 2026-12-29). Idle, the video GDSCs power off |
| Rotation | works | 2026-11-30, 7.3.0+, user | steinerd through the ADSP; portrait, both landscape directions and back, with the tail's `steinerd/top` `-x` |
| Light and proximity | works | 2026-12-03, 7.3.0+, user, probe | TCS3701 through the shared `hexagonrpcd`; automatic brightness follows the light (user), proximity answers (probe) |
| Compass and gyroscope | partial | 2026-12-03, 7.3.0+, probe / 2026-12-09, steinerd barbet/compass, probe | MMC56X3X magnetometer, LSM6DSR gyroscope and ICP101XX pressure through the shared `hexagonrpcd`. The sensor core has no rotation vector (this firmware never fused; stock Android fused in its own HAL), so steinerd fuses the heading itself. The core's `mag_cal` never learns the magnetometer's bias, so steinerd fits it from the raw readings while the phone turns and keeps it across restarts (phonewave#74). Fitted offline from a capture; the live heading after a fit is not checked yet |
| Fingerprint | works | 2026-12-23, 7.3.10-devices73, user | FPC1020 through its trusted application over QSEECOM (linux-perpetua#87): enroll, reboot, unlock, and the PIN beside it. The userspace is phonewave#44 |
| Suspend | works | 2026-12-22, devices-71, probe / 2026-12-26, 7.4.0-devices79, user | s2idle (`mem_sleep_default=s2idle`), woken by the RTC: over 30 RTC cycles on 7.3.10, 0 failures, with Wi-Fi, USB gadget and the modem back each time. The boot tail now allows suspend (`systemd/sleep.conf.d/70-phone-sleep.conf`); before, `systemctl suspend` was refused and Denial's idle sleep did nothing. Across a 60 s cycle, USB detached, Wi-Fi associated: CX (`cxsd`) 55.9 s, DDR 56.2 s, `adsp` 62.3 s, `modem` 57 s; AOSS (`aosd`) 0 while Bluetooth is on (the WCN3990 runs without deep sleep and holds XO) and 48.0 s with `bluetooth-suspend=idle-off` (phonewave #98) through `systemctl suspend`. A person woke it from idle suspend with the power key (2026-12-23, user). On 7.4 with linux-perpetua#261, which lets the Bluetooth controller deep-sleep, one 30 s RTC sleep with Bluetooth on: AOSS entered sleep 339 times and DDR was in self-refresh for about 25 s (2026-12-26, 7.4.0-devices76, probe) With linux-perpetua#340 the phone also suspends after it is unplugged from a computer; before, the UDC stayed configured and `usb-sleep-inhibit` held suspend off. On the flashed 7.4 image, unplugged, with the Bluetooth speaker connected, a 40 s `systemctl suspend`: AOSS 442 entries, CXSD 171; the speaker reconnected about 13 s after the resume. |
| Cooling | works | 2026-12-18, 7.3.7-devices50, probe / 2026-12-24, 7.3.10-devices75, probe | The thermal zones read (SoC, skin, charger, modem, Wi-Fi). Eight busy loops for 180 s on USB power: the CPU zones hold 80 to 83 C (passive trip 85 C), the big cores step down between 652 and 2304 MHz, the skin goes from 32 to 40 C (skin trips 45 and 49 C), and every cooling device is back to 0 once the load stops |
| Denial | partial | 2026-12-23, 7.3.10-devices73, user / 2026-12-25, boot-81 RAM images, probe | With its Vulkan renderer (Stagecraft) the GPU hung when an app window first appeared, and the shell drew nothing more (denial#470). The cause is Mesa's A620 register file (see GPU): Stagecraft's composition shader is 48 registers at 128 threads. With a Turnip built from mesa-denial's commit and phonewave#135's patch, 49 app launches ran on Vulkan without a fault; the current package hung on the first. Until that package is in the image, phonewave#131 (open) would run Denial on its GL renderer (`DENIAL_NO_VULKAN=1`), which ran eight boots of up to an hour without a fault |
| Native apps | ? | | |
| Android apps | works | 2026-12-23, 7.3.10-devices73, user | Droidloom. The cell's Turnip mis-rendered into UBWC images (icons with holes), so the phone runs it without UBWC (`droidloom-noubwc.service`, droidloom#184). The cell's Mesa 26.3.0 has the same wrong A620 entry as the host's (mesa/mesa#17406); whether that caused the holes is not tested, and on 2026-12-25 they did not show with UBWC on |

## pong: Nothing Phone (2) (SM8475)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-11-17, pong build 49, user | `boot_a`, the slot the bootloader starts; the shared image on `userdata` |
| Display | untested | | Visionox NT37705, 1080x2412 at 60, 90 or 120 Hz. Worked on pong build 49 (2026-11-17, user) with one DSC encoder. Perpetua 9cac3ade uses as many DSC encoders as layer mixers and has not run on the phone. The driver keeps what the bootloader set up: Linux's own panel reset leaves it black |
| Brightness | works | 2026-11-17, pong build 49, user | |
| Wake from screen off | untested | | Since perpetua 9cac3ade screen off is the panel's sleep mode, screen on wakes it; build 49 turned the backlight to zero instead |
| GPU | works | 2026-11-17, pong build 49, user | Adreno 730 with the image's mesa-denial |
| Touch | works | 2026-11-17, pong build 49, user | Goodix GT9916 |
| Keys | works | 2026-11-17, pong build 49, user | |
| Haptics | works | 2026-11-17, pong build 49, user | AW86927 on I2C18 |
| Storage | works | 2026-11-17, pong build 49, probe | UFS |
| USB device | works | 2026-11-17, pong build 49, probe | SSH over USB |
| USB host | untested | | The Type-C connector, orientation and role switch are described; a host cable was not tried |
| Video out (USB-C) | not started | | The QMP combo PHY is described; no DisplayPort path |
| Charging | works | 2026-11-17, pong build 49, probe | Through the ADSP's pmic-glink |
| Battery | works | 2026-11-17, pong build 49, probe | battmgr |
| Wi-Fi | works | 2026-11-17, pong build 49, probe | QCA6490, ath11k |
| Bluetooth | works | 2026-11-17, pong build 49, probe | WCN6855 firmware |
| Speakers | works | 2026-11-17, pong build 49, user | Two TFA9873 amplifiers; the stream volume is capped at -6 dB, since they have no speaker protection |
| Microphones | not started | 2026-11-17, pong build 49, probe | The WCD9385 is not in the device tree: its SoundWire slave re-attaches and capture fails |
| Headphone jack | not started | | |
| Mobile data | untested | | The IPA is not described, and the SIM tried had no data |
| SMS | untested | | |
| Calls | untested | | |
| Call audio | not started | | |
| VoLTE | untested | | |
| GNSS | not started | | |
| NFC | not started | | |
| Camera | not started | | No CAMSS for SM8450 on perpetua |
| Video decode | not started | | |
| Rotation | works | 2026-11-17, pong build 49, probe | steinerd reports the accelerometer |
| Light and proximity | works | 2026-11-17, pong build 49, probe | steinerd reports both |
| Compass and gyroscope | works | 2026-11-17, pong build 49, probe | steinerd reports both |
| Fingerprint | not started | | Goodix, not in the device tree |
| Suspend | works | 2026-12-27, devices-658, probe | `s2idle` (`rtcwake -m mem -s 5` rc=0, `cxsd` collapsed for the full 5 s, USB ECM and Wi-Fi 7 reconnected cleanly on wake); PMK8850 RTC + SDAM `rtc-offset@7c` preserves wall-clock time across resets |
| Cooling | works | 2026-12-27, devices-658, probe | PMK8850 VADC board/USB/charger/display/flash/Wi-Fi/wireless/XO thermistors and thermal zones; `xo-thermal` throttles CPUs and GPU at 78 C |
| Flashlight | works | 2026-12-27, devices-658, probe | PMH0101 dual LEDs (`white:flash-1`, `yellow:flash-0`) |
| IR blaster | works | 2026-12-27, devices-658, probe | `ir-spi` on `spi0` (`/dev/lirc0`, gpio83 MOSI + gpio159 level shifter); `ir-ctl` raw/NEC TX succeeds |
| Denial | works | 2026-11-17, pong build 49, user | |
| Native apps | works | 2026-11-17, pong build 49, user | |
| Android apps | works | 2026-11-17, pong build 49, user | Droidloom |

## rtwo: Motorola Edge 40 Pro (SM8550)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | `boot_b` and `init_boot_b`, stock firmware W1TRS36H.56-13-1-4 from `modem_b`; with the shared init_boot it reaches the install screen in 11 s. The Edge+ of 2023 (XT2301-1) too, with stock V1TRS35H.60-33-5 |
| Display | works | 2026-12-03, perpetua 3b15d65f3c04, user | CSOT NT37705, 1080x2400 at 48, 60, 90, 120 or 165 Hz |
| Brightness | works | 2026-12-03, perpetua 3b15d65f3c04, user | |
| Wake from screen off | works | 2026-12-03, 7.3.0+, user | Power key |
| GPU | works | 2026-12-02, 7.3.0+, user | Adreno 740 with the image's mesa-denial; `modem_b`'s microcode in the boot tail (the image has no linux-firmware), the zap shader from `modem_b` |
| Touch | works | 2026-12-03, perpetua 3b15d65f3c04, user | Goodix GT9916 |
| Keys | works | 2026-12-02, 7.3.0+, user | |
| Haptics | works | 2026-12-02, 7.3.0+, user | PM8550B LRA, hapticd |
| Storage | works | 2026-12-02, 7.3.0+, probe | UFS |
| USB device | works | 2026-12-02, 7.3.0+, probe | SSH over USB 2.0 |
| USB host | works | 2026-12-04, 7.3.0+, probe | A USB-C adapter's USB 2.0 hub and its devices enumerate |
| Video out (USB-C) | works | 2026-12-05, 7.3.0+, user | DisplayPort alt mode through the PS5169 redriver and FSA4480, both orientations; pin assignment D at HBR2 on two lanes, 1920x1080 at 60 Hz on an HDMI adapter. Denial blanks it with the phone's panel |
| Charging | works | 2026-12-02, 7.3.0+, probe | Through the ADSP's pmic-glink, at its default (9 V, 3 A). The firmware ignores charge thresholds; the kernel holds the limit itself |
| Battery | works | 2026-12-02, 7.3.0+, probe | battmgr |
| Wi-Fi | works | 2026-12-02, 7.3.0+, probe | WCN7850 |
| Bluetooth | works | 2026-12-02, 7.3.0+, probe | WCN7850 |
| Speakers | works | 2026-12-02, 7.3.0+, user | Two WSA883x; no speaker protection, so the stream gain is capped at unity and the UCM profile keeps the amplifiers under the kernel's caps. Left is the top speaker |
| Microphones | works | 2026-12-03, 7.3.0+, probe | WCD9385: the handset mic (AMIC1) and the speakerphone mic (AMIC3) as UCM Mic1 and Mic2, mapped with a speaker tone; stock's gains |
| Headphone jack | none | | |
| Mobile data | works | 2026-12-02, 7.3.0+, probe | dmail on giffgaff, 5G; ping and HTTPS |
| SMS | works | 2026-12-02, 7.3.0+, user | Sent and received |
| Calls | partial | 2026-12-02, 7.3.0+, user | A call to voicemail connects. No call since call audio came, for want of a SIM with service |
| Call audio | partial | 2026-12-28, 7.4.0 with the phone's kernel PR, probe | The ADSP's voice graphs, stock's handset path with Fluence, start and stop behind the UCM `Voice Call` verb: the earpiece is the top speaker alone, the speakerphone both, Mic1; eight volume levels, both amplifiers on. Not yet heard in a real call |
| VoLTE | works | 2026-12-02, 7.3.0+, probe | IMS registers on giffgaff through dmail's `[ims]` |
| GNSS | partial | 2026-12-28, 7.4.0 with the phone's kernel PR, probe | The modem's engine takes the framework client type (1). `dmailctl location` by a window, cold with predicted orbits: heard 8 satellites and made no fix in 90 s, when the modem ended the session. That was without a rough position; not tried since dmail gives one |
| NFC | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | NXP SN series on `nxp-nci`: neard's poll loop selects a card with two protocols (ISO-DEP and T2T), and it answers neard's commands. Reading and writing an NDEF tag untested, no tag at hand |
| Camera | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | Four cameras through CAMSS and braun: OV50A40 main (4096x3072), S5KJN1 ultrawide, IMX663 telephoto and OV60A40 front, 30 fps, upright, with stock's colours; the first three focus. No OIS, no full-resolution modes |
| Video decode | works | 2026-12-03, 7.3.0+, probe | Iris with `vpu30_4v.mbn` from `modem_b`: H.264, HEVC and VP9 bit-exact against software at 1080p; AV1 drops its first frame |
| Rotation | partial | 2026-12-28, 7.4.0 with the phone's kernel PR, user | lsm6dso through the ADSP: the right edge up reads `right-up`. The screen has not been seen to turn yet, perhaps for its setting |
| Light and proximity | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | tcs3720 through the ADSP: the light reports, and a hand over the earpiece reads as near |
| Compass and gyroscope | works | 2026-12-02, 7.3.0+, probe | lsm6dso and qmc6308 through the ADSP |
| Fingerprint | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | Goodix G3s optical ("SZ" goodixfp64) on `tee-fp`, through fprintd and fingerprint-phonewave like the other phones, lit by the panel through `/dev/fp_illumination`: the PIN moved into the TEE's Gatekeeper at the next unlock, Settings enrolls, and the finger unlocks 0.3 s after touch, also after sleep and after a restart |
| Suspend | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | `s2idle`: with the radios off and the fingerprint service on, 24 of 27 s with CX, DDR and XO down; Wi-Fi keeps its link through sleep, and touch, speakers, cameras and the fingerprint sensor come back. A modem that finds no service keeps DDR up, and Bluetooth, while on, XO. No night with a SIM in service yet |
| Cooling | ? | | |
| Denial | works | 2026-12-02, 7.3.0+, user | |
| Native apps | ? | | |
| Android apps | works | 2026-12-27, devices-659, probe | Droidloom (`0.1.0-74.22` + `droidloom-gapps-49`) starts cell `u1000` cleanly on Wayland |
| Flashlight | works | 2026-12-28, 7.4.0 with the phone's kernel PR, user | PM8550, two channels (`white:flash-0`) |

## ivan: OnePlus Nord CE 2 5G (MT6877)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-06, devices-62, user | Non-A/B single `boot` (32 MiB, header v2, stock DTB table kept for LK, FDT handoff, erofs tail). Stock firmware `IV2201_11_A.13` mounted read-only from `super` (`vendor`, `odm`) and `nvdata` |
| Display | works | 2026-12-06, devices-62, user | Samsung AMS643AG01 OLED, 1080x2400 at 60/90 Hz, hardware TE sync, always-on display ambient mode |
| Brightness | works | 2026-12-06, devices-62, user | |
| Wake from screen off | works | 2026-12-06, devices-62, user | Power key and FT3518 double-tap-to-wake |
| GPU | works | 2026-12-06, devices-62, user | Mali-G68 MC4 (Valhall v9 JM) on Panfrost and PanVK (`mesa-denial` + `vulkan-panfrost-denial`) |
| Touch | works | 2026-12-06, devices-62, user | FocalTech FT3518 (`edt-ft5x06`) with DT2W and screen-off FOD contacts |
| Keys | works | 2026-12-06, devices-62, user | Power and volume keys |
| Haptics | works | 2026-12-06, devices-62, user | MT6359 VIBR LDO ERM (`regulator-haptic`) via `hapticd` with 35 ms floor |
| Storage | works | 2026-12-06, devices-62, probe | 128 GB UFS (`ufshcd-mtk`) and microSD slot (`mmc0` / `msdc1`) |
| USB device | works | 2026-12-06, devices-62, probe | MTU3 + T-PHY v2: USB 2.0 ECM SSH, ACM serial, FunctionFS fastboot |
| USB host | not started | | Peripheral/sink-only (`otg-en` low) |
| Video out (USB-C) | none | | USB 2.0 only |
| Charging | works | 2026-12-06, devices-62, user | MT6360 TCPC USB-C PD (9 V / 2 A = 18 W negotiated) + BC1.2 + MPS MP2650 2S buck-boost charger (~15 W into 2S pack) |
| Battery | works | 2026-12-06, devices-62, user | TI BQ28Z610 2S fuel gauge |
| Wi-Fi | works | 2026-12-06, devices-62, user | MT6635 consys Wi-Fi 6 (`mt7921-soc`, 2.4/5 GHz WPA2) with per-unit `nvdata` RF calibration |
| Bluetooth | works | 2026-12-06, devices-62, probe | MT6635 consys BTIF (`btmtksoc`) with `radio-addr` persistent MAC |
| Speakers | works | 2026-12-06, devices-62, user | TFA9873 bottom speaker + MT6359 earpiece (`oneplus-ivan` UCM2) |
| Microphones | works | 2026-12-06, devices-62, probe | MT6359 internal mics |
| Headphone jack | untested | | 3.5 mm jack (`mt6359-accdet` + UCM2 wired) |
| Mobile data | works | 2026-12-05, devices-57, probe | MD1 5G/4G modem (`mtk_ccci` + DPMAIF `ccmni0..7` + `mtk-ccci-fsd` + `dmail` `[at]`) |
| SMS | works | 2026-12-05, devices-57, probe | Sent and received via `dmail` PDU |
| Calls | untested | | |
| Call audio | not started | | |
| VoLTE | untested | | |
| GNSS | not started | | |
| NFC | partial | 2026-12-05, devices-52, probe | `nfc0` probes; tag read untested |
| Camera | works | 2026-12-06, devices-62, user | All 4 sensors (64 MP OV64B + LC898217 AF, 8 MP IMX355, 2 MP GC02M1, 16 MP IMX471) on MT6877 ISP 6s SENINF/CAMSV + `braun` Vulkan compute preview ISP + MT6360 flash LED |
| Video decode | not started | | |
| Rotation | works | 2026-12-06, devices-62, user | ICM42607P IMU on SPI2 via `steinerd` IIO backend |
| Light and proximity | works | 2026-12-06, devices-62, probe | AMS TCS3701 on I2C1 via `steinerd` |
| Compass and gyroscope | works | 2026-12-06, devices-62, probe | AK8975/MMC magnetometer and ICM42607P gyro via `steinerd` |
| Fingerprint | works | 2026-12-06, devices-62, user | Goodix G3s under-display optical sensor via Trustonic Kinibi 500a TEE (`trustonic-daemon`, `g3s-resident`, `trustonic-gatekeeper`, `/dev/fp_illumination` HBM) |
| Suspend | untested | | `s2idle` default + PSCI cpuidle + consys/TEE/MTU3 suspend hooks in kernel |
| Cooling | works | 2026-12-06, devices-62, probe | MT6877 LVTS thermal sensors + CPU/GPU cooling |
| Denial | works | 2026-12-06, devices-62, user | |
| Native apps | works | 2026-12-06, devices-62, user | All GPUI apps (`calls`, `camera`, `messages`, `sensors`, `settings`, `polkit`) accelerated on PanVK Vulkan |
| Android apps | works | 2026-12-06, devices-62, user | Droidloom |

## pissarro: Xiaomi Redmi Note 11 Pro+ 5G (MT6877)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-10, devices-28, probe | Slot `_b` only (`boot_b`, 128 MiB, header v2, stock DTB table kept for LK, FDT handoff, 13 MiB erofs tail). Stock firmware `V816.0.15.0.TKTEUXM` mounted read-only from `super/vendor_b` (`ext4`, multi-extent via `dmsetup`) and `nvdata` (`stock-firmware` SHA-256 verified). `boot_b` is UFS write-protected in Linux and flashes from LK fastboot; `reboot bootloader` / `reboot fastboot` sets `RTC_PDN1` + `WDT_NONRST_REG2`, and MT6359 `RG_PWRHOLD` handles clean power-off |
| Display | works | 2026-12-09, devices-16, user | Native `mediatek-dpu` MT6877 video mode (OVL0 shadow flips + `MUTEX0` + mode-aware RDMA0 QoS + safe-window SOF gating without bogus `MUTEX_GET`) + `xiaomi,pissarro-k16` DSC OLED (1080x2400 at 60 Hz and 120 Hz, `/dev/dri/card0`, blank/unblank `0x28`/`0x10`/`0x11`/`0x29`; pure video-mode panel with no GRAM / hardware AOD) |
| Brightness | works | 2026-12-09, devices-6, probe | 11-bit `DSI_VM_CMD` DCS `0x51` backlight (`0..2047`) |
| Wake from screen off | works | 2026-12-09, devices-21, user | Power key and Goodix GT9896 double-tap-to-wake (gesture mode `0x0500` on `event2`); clean screen-off and wake without green static |
| GPU | works | 2026-12-09, devices-15, probe | Mali-G68 MC4 (`panfrost` `/dev/dri/card1` + `renderD128`, `id 0x9204`, `shader_present=0x50005`, `vproc2` DVFS 385..950 MHz verified via hardware cycle counter, 18.2 GB/s bandwidth, PanVK + Denial GPU interaction floor active) |
| Touch | works | 2026-12-09, devices-12, user | Goodix GT9896 (`goodix-gt9896` at `i2c0@5d`, fw `03030008`, 8640x19200, `/dev/input/event1`, `drm_panel_follower`) |
| Keys | works | 2026-12-09, devices-12, user | Power and Volume Up (`mtk-pmic-keys`), Volume Down (`gpio-keys` GPIO 116 / EINT 59) |
| Haptics | works | 2026-12-09, devices-12, user | Awinic AW8697 LRA (`aw8697-haptics` at `i2c7@5a`, chip ID `0x97`, EINT 60, hardware CONT mode 170 Hz + auto-brake, `FF_RUMBLE`) |
| Storage | works | 2026-12-09, devices-2, probe | 256 GB SK Hynix UFS (`H9HQ21AFAMADAR`, `ufshcd-mtk`) |
| USB device | works | 2026-12-09, devices-15, probe | MTU3 + T-PHY v2: USB 2.0 ECM SSH, ACM serial, FunctionFS fastboot |
| USB host | not started | | Peripheral/sink-only |
| Video out (USB-C) | none | | USB 2.0 only |
| Charging | works | 2026-12-11, devices-30, user | MT6360 TCPC USB-C PD (`9 V / 3 A` = 27 W and `12 V / 2.5 A` = 30 W sink PDOs) + BC1.2 + dual BQ25980/CPCHIPX VBUS OVP pass gates (`bq25980_charger` at `i2c11@65`/`0x67`, 14 V `VAC_OVP` with POR IRQ/resume recovery) + MPS MP2762 (`mp2650_charger` at `i2c11@5c`, 3 A limit; buck dropout limits 9 V PD above ~8.5 V pack voltage, full ~25 W on 12 V PD or low SoC) |
| Battery | works | 2026-12-09, devices-5, probe | TI BQ28Z610 2S fuel gauge (`i2c9@55`) |
| Wi-Fi | works | 2026-12-09, devices-15, probe | MT6635 consys (`mtk-consys` + `mt7921-soc`, SPM `srclken_o1` + `vcn33-1` & `vcn33-2` at 3.3 V, `soc5_0` `1_1` fw + per-unit `nvdata` NVRAM): 2.4 GHz and 5 GHz (80 MHz 2x2 MIMO HE-NSS 2, balanced chains `-56 [-60, -58] dBm`, DHCP + ping + 30 Mbit/s HTTPS verified) |
| Bluetooth | works | 2026-12-09, devices-12, probe | MT6635 consys BTIF (`btmtksoc`, `hci0` UP, BLE discovery finds 7+ devices) |
| Speakers | partial | 2026-12-09, devices-9, probe | Dual Cirrus Logic CS35L41 Rev B2 (`i2c7@40` Bottom, `i2c7@42` Top, shared reset GPIO 138, EINT 45/64) + MT6877 AFE ALSA card `0 [xiaomipissarro]`; UCM2 profile and playback untested |
| Microphones | partial | 2026-12-09, devices-9, probe | MT6359 codec capture PCMs registered; recording untested |
| Headphone jack | partial | 2026-12-09, devices-9, probe | 3.5 mm jack (`mt6359-accdet`, `Headset Jack` input device probes); audio routing untested |
| Mobile data | partial | 2026-12-09, devices-12, probe | MD1 disabled in DT until NVRAM/DRDI is resolved (booting MD1 without it asserts `custom_nvram_sec.c (-1001)` and resets CONSYS); BROM/DPMAIF/HS1+HS2/SIM1+SIM2 RPCs verified on devices-9 |
| SMS | untested | | Blocked on MD1 NVRAM/DRDI |
| Calls | untested | | Blocked on MD1 NVRAM/DRDI |
| Call audio | not started | | |
| VoLTE | untested | | |
| GNSS | not started | | |
| NFC | partial | 2026-12-09, devices-9, probe | NXP NCI (`nxp-nci_i2c` at `i2c3@28` via `imp_iic_wrap_e`, `nfc0` probes); tag read untested |
| Camera | not started | | Sensors identified (`S5KHM2SD`, `S5K4H7`, `GC02M1`, `IMX471`, `fan53870@35`, `rt5133`) |
| Video decode | not started | | |
| Rotation | works | 2026-12-09, devices-17, user | InvenSense ICM-40607 accel on `spi2` (`inv_icm42600`) with direction-3 `mount-matrix` (`0, -1, 0; 1, 0, 0; 0, 0, 1`) via `steinerd` |
| Light and proximity | partial | 2026-12-09, devices-21, user | Front ROHM BU27030NUC ALS on `i2c6@38` (`rohm-bu27030`, 256x behind-bezel calibration) works via `steinerd`; no dedicated optical IR proximity sensor hardware (stock uses Elliptic Labs ultrasonic virtual proximity) |
| Compass and gyroscope | works | 2026-12-09, devices-19, user | Asahi Kasei AK09919 magnetometer on `i2c6@0e` (`ak8975`, big-endian + fixed 0.15 uT/LSB + direction-3 `mount-matrix`) and ICM-40607 gyro on `spi2` via `steinerd` |
| Fingerprint | works | 2026-12-10, devices-28, user | Side power-button FPC1542 capacitive sensor (`spi5`, reset GPIO 21, IRQ GPIO 22, `/dev/tee_fp`) via Microtrust Beanpod `iSEE` (`teei/400`) TEE (`drivers/tee/beanpod/`, MT6359 `mediatek,min-year = <1968>` RTC epoch for Soter TA signature verification, `beanpod-daemon`, `fpc-resident`, `beanpod-gatekeeper`, `Contact=sensor` in `fingerprint-phonewave`); PIN enrollment, fingerprint enrollment, retry, and lockscreen unlock verified |
| Suspend | untested | | |
| Cooling | works | 2026-12-09, devices-5, probe | MT6877 LVTS thermal zones + CPUfreq/CCI DVFS active |
| Denial | works | 2026-12-09, devices-15, user | Denial 0.6.14 + Stagecraft Vulkan / Impeller on PanVK at 120 Hz (`DENIAL_UI_CPU_MIN=1024`, panfrost GPU interaction floor active) |
| Native apps | works | 2026-12-09, devices-12, user | Settings and GPUI apps accelerated on PanVK |
| Android apps | partial | 2026-12-09, devices-12, probe | Droidloom services running; end-to-end app launch untested |

## vili: Xiaomi 11T Pro (SM8350)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-14, devices-24, user | Android boot header v3 (`boot_b`, no `init_boot`, 20 MiB erofs tail via `devices/vili/boot/build-boot.sh`); full Phonewave root on `userdata` (expanded to 218 GB), stock firmware `V14.0.18.0.TKDEUXM` verified from `modem_b`; `reboot bootloader` reboots cleanly via `nvmem-reboot-mode` |
| Display | works | 2026-12-14, devices-24, user | CSOT 1080x2400 120 Hz AMOLED (`csot,nt37705-vili`) over single-slice DSC command-mode DSI0 (460 MHz MDP clock, 0 underflows); Denial runs at 120 Hz |
| Brightness | works | 2026-12-14, devices-24, user | Big-endian 12-bit DCS `0x51` backlight (`0..4095`) |
| Wake from screen off | works | 2026-12-14, devices-52, user | Power key and double tap to wake (`stfts-spi` DRM panel follower enters low-power double-tap gesture mode on screen off and reports `KEY_WAKEUP` on `stfts_spi Gesture`) |
| GPU | works | 2026-12-14, devices-24, user | Adreno 660 (`msm` + `a660_sqe.fw`, `a660_gmu.bin`, `a660_zap.mbn`): Denial and Droidloom native Mesa/Turnip acceleration on `/dev/dri/card0` + `renderD128` |
| Touch | works | 2026-12-14, devices-24, user | STMicroelectronics FTS SPI SALIXP (`st,fts-spi` on SPI11, chip ID `0x3640`, 16-bit `10800x24000`, multi-touch scan mode `0x00 0x01`); accurate across Denial Setup and shell |
| Keys | works | 2026-12-14, devices-24, user | Power (`pmk8350_pon` pwrkey), Volume Down (`pon_resin`), Volume Up (`gpio-keys` PM8350 GPIO 6) |
| Haptics | works | 2026-12-14, devices-26, user | PM8350B HAP520_HV (`REVISION2 = 2`, 640-byte FIFO, `qcom-spmi-haptics` at 1.65 V / 5880 us LRA period) through `hapticd` (`builtin evdev intensity=true`, 0 faults) |
| Storage | works | 2026-12-27, devices-662, user | 256 GB UFS (`ufshcd-qcom`), root expanded to 218 GB. The home and Droidloom's data are encrypted with fscrypt (`phonewave-encryption`, `migrate`, every entry checked), sealed under TrustZone KeyMint (`qcom-qseecom-keymint-disk`, SM8350 `keymaster64` Keymaster 4 over QSEECOM, `keymint.conf` from the stock versions; `qcom-qseecom-keymint-selftest` passes) and the lock PIN in TrustZone Gatekeeper, plus a recovery key. File contents go through the UFS ICE v3.2.0 with the root mounted `inlinecrypt`: `fscrypt: AES-256-XTS using blk-crypto (native)`. ICE and UFS vote CX 64 at 75 MHz and 256 at 300 MHz; encrypted reads 20 of 20 right at CX 128 with the screen off, 3 of 3 after sleep. The journal, NetworkManager's connections and state, the Bluetooth pairings, fprintd's records and dmail's messages are under the same key. Needs a kernel with the SM8350 ICE node (perpetua/v7.4, 646); without it the CPU does the work |
| USB device | works | 2026-12-14, devices-24, probe | USB 2.0 HS gadget (SSH over ECM on `10.77.71.2`, rescue FunctionFS fastboot) |
| USB host | untested | | |
| Video out (USB-C) | none | | USB 2.0 lanes only (no QMP USB3/DP PHY wired) |
| Charging | works | 2026-12-14, devices-24, probe | ADSP PMIC GLINK (`qcom_battmgr` with Xiaomi SM8350 property layout) + FSA4480 Type-C SBU mux (`i2c13@42`) |
| Battery | works | 2026-12-14, devices-24, probe | 2S 5000 mAh pack (`k3s_5000mah`) via `qcom-battmgr-bat` (voltage, current, temperature, capacity, cycle count verified) |
| Wi-Fi | works | 2026-12-14, devices-24, user | WCN6855 hw1.1 (`ath11k_pci` on PCIe0 Gen2, stock `amss.bin`/`m3.bin`/`bd_k3s.elf`/`regdb.bin` in `WCN6855/hw1.1/`, trimmed WMI config for arena 5 SRAM): `wlp1s0` auto-connects with deterministic `radio-addr` MAC, DHCP and internet working |
| Bluetooth | works | 2026-12-14, devices-24, probe | WCN6855 hw1.1 on UART18 (4-wire CTS/RTS/TX/RX, `qca/hpbtfw10.tlv` + `qca/hpnv10.bin`): `hci0` UP with deterministic `radio-addr` public address concurrently with Wi-Fi |
| Speakers | works | 2026-12-14, devices-48, user / 2026-12-16, devices-564, probe | Dual Cirrus Logic CS35L41 Rev B2 (`i2c8@40` Left, `i2c8@41` Right, shared reset GPIO 15) over `TERTIARY_TDM_RX_0` (48 kHz 24-bit in 32-bit slots, 8 slots at 12.288 MHz) via `qcom,sm8250-sndcard`; `cs35l41-protection@controlC0` (the boot tail's `cs35l41-protection.conf`) loads stock Halo DSP speaker protection (`cirrus/cs35l41-dsp1-spk-prot-vili.{wmfw,bin}`) with factory `persist` calibration, the same controls and levels as the old `vili-speakers` (probe 2026-12-16), UCM2 exposes stereo `Speaker` and `Earpiece`, and `q6asm-dai` drops `S24_LE` on playback so PipeWire negotiates full-scale `S16_LE` |
| Microphones | works | 2026-12-14, devices-51, user | WCD938x over Bolero v2.1 (`rxmacro`/`txmacro`/`vamacro`, SoundWire v1.6.0 `swr1`/`swr2` with `qcom,qcm6490-lpassaudiocc` CGCR reset, `qcom,tx-port-mapping = <2 2 3 4>`) and `alsa-ucm-phonewave` UCM2 profile (`sm8250/Xiaomi 11T Pro`); `Mic1` (`AMIC1` bottom primary mic) and `Mic2` (`AMIC5` top mic) capture cleanly through PipeWire in `S16_LE` (`AMIC4` back mic also verified via ALSA); in-hand voice verified on live VoLTE call |
| Headphone jack | none | | USB-C audio only (FSA4480) |
| Mobile data | works | 2026-12-14, devices-31, probe | 5G on Iliad (`222-50`, APN `iliad`, signal 76%), `rmtfs_mem` aligned to 4 MiB in `0x0..0xdfffffff`, SM8350 IPA v4.9 endpoints (`rx = 2`, `tx = 20`) in `dmail/device.toml`; `rmnet_data0` (`10.159.160.101/30`, carrier DNS `83.158.240.241`) pings `1.1.1.1` (0% loss, ~61 ms) and completes HTTPS requests over the cellular bearer alone |
| SMS | works | 2026-12-14, devices-31, probe | Send and receive verified end-to-end via `dmail` (`dmailctl sms send self` + `dmailctl sms listen`) on Iliad |
| Calls | works | 2026-12-14, devices-51, user | VoLTE calls over `dmail` on Iliad 5G: incoming and active call lifecycle with `callaudio` switching cleanly between `HiFi` and `Voice Call` |
| Call audio | works | 2026-12-14, devices-51, user | Two-way speech verified on live VoLTE call via QDSP6 APR `q6voice` (`VoiceMMode1`, `TERTIARY_TDM_RX_0` 24-bit stereo + `TX_CODEC_DMA_TX_3` 16-bit mono `DEC0`, MVM dual-control, CVS TX mute, CVP RX MFC volume) and `alsa-ucm-phonewave` `Voice Call` (`Earpiece`, `Speaker`, `Mic`); `cs35l41-protection` restarts `callaudio.service` once Halo DSP protection is ready |
| VoLTE | works | 2026-12-14, devices-51, user | `dmail` registers IMS on Iliad 5G (`org.dmail.Modem1.Ims = "registered"`) via `[ims]` in `boot/tail/dmail/device.toml` with mobile data up beside it; two-way voice calls verified |
| GNSS | works | 2026-12-14, devices-53, user | Modem QMI Location engine through `dmail` (`dmailctl xtra` predicted orbits + `dmailctl location`): first fix in 14.2 s by a window, converging to ±3.8 m with 27-28 satellites used (23/62 tracked), clean engine shutdown on exit |
| NFC | works | 2026-12-14, devices-53, user | NXP SN110T NCI 2.0 (`nxp-nci_i2c` at `i2c15@28`, `nfc0`): first-try `DEV_UP`/`DEV_DOWN` with zero errors (`gpio87` pull-down and cold-mode IRQ fix); NTAG215 Amiibo UID (`04BF888AB24880`) and pages `0..23` read over `AF_NFC` raw socket |
| Camera | works | 2026-12-27, devices-662, user | All four cameras and both focus actuators through SM8350 CAMCC/CAMSS/CCI, PM8008 (`pm8008i@8`), `braun`, and Denial Camera app (untuned): 1x main `s5khm2` (4000x3000 9-in-1 binned over 3-trio C-PHY on `csiphy2`, `dw9800v` focus), 0.6x ultrawide `imx355` (3280x2464 D-PHY on `csiphy1`), 2x telemacro `s5k5e9` (2592x1944 2-lane D-PHY on `csiphy0`, `dw9800v` focus), and front `ov16a1q` (2304x1728 binned D-PHY on `csiphy3`); orientation, colors, switching, and autofocus verified. The focus motors rest mid-scale, so the lens starts from the middle of its travel (662) |
| Video decode | works | 2026-12-14, devices-49, probe | `qcom-iris` (`aa00000.video-codec`) with stock 4-pipe `vpu20_4v.mbn` in the tail: H.264, HEVC, and VP9 at 1080p, HEVC at 4K, and 10-bit HEVC at 1080p decode bit-exact against software through FFmpeg `v4l2m2m` (1.1x to 3.3x real time); idle runtime PM suspends cleanly after 3 s and resumes without errors (`h264_v4l2m2m` encoder on `/dev/video1` resets the device) |
| Rotation | works | 2026-12-14, devices-26, user | SLPI (`fastrpc-sdsp`) through `hexagonrpcd` + `steinerd`: `lsm6dso` accelerometer live (needs `fdt-handoff` `keep-bootargs = "androidboot.slot_suffix="`, `fastrpc` `client_id >= 1000`, and `boot/tail/hexagonrpcd/socinfo/`); SLPI registry load takes ~70 s on boot because read-only `hexagonrpcd` retries `temp.json` writes |
| Light and proximity | partial | 2026-12-14, devices-26, user | `ams AG tcs3701` ambient light live in `steinerd` and Sensors app; no hardware proximity sensor (stock uses ultrasonic virtual proximity) |
| Compass and gyroscope | works | 2026-12-14, devices-26, user | `lsm6dso` gyroscope, `ak0991x` magnetometer, `bosch_bmp285` barometer, gravity, rotation vector and step detect live on SLPI |
| Fingerprint | works | 2026-12-28, devices-669, user | Side power-button FPC1542 capacitive sensor (`fpc,fpc1542`, IRQ GPIO 38, reset GPIO 39, `/dev/tee_fp`) via QTEE (`fpccet.elf`, `fpc-qtee-resident.service`, `Contact=sensor`) and hardware Gatekeeper (`keymaster64` over `/dev/qseecom_app`, `qseecom-secure-storage.service`, `qseecom-gatekeeper.socket`); PIN enrollment, fingerprint enrollment, lock-screen unlock (~125-219 ms), and wrong-finger rejection verified |
| Suspend | works | 2026-12-25, devices-646, probe | The boot tail allows suspend since 2026-12-25 (`systemd/sleep.conf.d/70-phone-sleep.conf`); before, `systemctl suspend` was refused and the phone never slept by itself. 9 of 9 s2idle sleeps clean on 7.4, three of them through `systemctl suspend`; `cxsd` and `aosd` stay 0. Wake on Wi-Fi, asked for by the image since 2026-12-17, crashed the WCN6855 hw1.1 firmware on the way into sleep and hung the phone; ath11k no longer offers it there (646). Before, on devices-55: s2idle (`mem_sleep_default=s2idle`), woken by the RTC (4/4 cycles clean, 0 failures); across 120 s unplugged with 5G DRX active, DDR self-refresh (`ddr` / `0xd4`) reaches 97.4% (116.9 s / 120 s), `adsp` 99.5%, `slpi_island` 100%, `cdsp` 100%, `modem` 97.2%, and APSS `cluster0` enters `S1` (`aoss_sleep`), while `cxsd` and `aosd` remain 0. Fixed unbound `crypto@1dfa000` holding `mc_virt`/`aggre2_noc` `sync_state` (DDR now scales down to 200/451 MHz), CS35L41 IRQ `gpio44`/`gpio79` pull-down hibernate/wake storm (118 IRQs/s -> 0), `TERT_TDM_CLK` leak keeping ADSP awake, UFS `spm_lvl=5`, SLPI `smp2p-sleepstate`, and `clk_ignore_unused`/`pd_ignore_unused` removal; Wi-Fi, Bluetooth, and 5G resume cleanly (`charge_counter` unchanged over 2 min, <0.25 W on 2S pack, `voltage_ocv` 8490 -> 8482 mV). Nothing suspends the phone on its own yet (its tail does not turn sleep on, `70-phone-sleep.conf`) |
| Cooling | works | 2026-12-14, devices-56, probe | 42 thermal zones active with zero errors: 29 SoC TSENS zones (`cpu0..3` -> `cpufreq-cpu0` at 90/95 C, `cpu4..7` -> `cpufreq-cpu4/7` at 90/95 C, `gpu-top/bottom` -> `devfreq-3d00000.gpu` at 85 C), 4 PMIC temp alarms (`pm8350`, `pm8350b`, `pmr735a` reading real VADC die temps; `pm8350-thermal` throttles `cpu4..7` + `gpu` at 95 C), 8 `pmk8350_adc_tm` board thermistors (`xo-thermal` throttles `cpu0..7` + `gpu` at 78 C / critical 90 C; `quiet-thermal` board/skin throttles `cpu4..7` + `gpu` at 47 C and `cpu0..7` + `gpu` at 52 C; plus `charger`, `wifi`, `usb-conn`, `laser`, `pa0`, `pa1` reading 25.2-33.2 C idle), `qcom-battmgr-bat`, and `ath11k_thermal`. Verified active CPU/GPU throttling and clean recovery on all mapped zones via `emul_temp`, plus real 21 s CPU4..7 load response (`pm8350` 29.0 -> 41.5 C, `quiet` 30.5 -> 34.9 C, `xo` 28.8 -> 31.7 C) with 0 idle ADC-TM IRQs |
| Denial | works | 2026-12-14, devices-24, user | Denial OS Setup and shell running at 120 Hz on Adreno 660 |
| Native apps | works | 2026-12-14, devices-24, user | |
| Android apps | works | 2026-12-14, devices-49, user | Droidloom running with native Adreno 660 Mesa/Turnip acceleration |
| Flashlight | works | 2026-12-13, devices-23, probe | PM8350C dual-tone flash controller (`white:flash` LED1+LED4, `yellow:flash` LED2) via `leds-qcom-flash`, 0 faults |
| IR blaster | partial | 2026-12-14, devices-56, probe | `ir-spi` on SPI1 (`984000.spi`, `gpio8..11` `qup1` 6 mA, 19.2 MHz max, active-high MOSI matching stock) registers `/dev/lirc0` (`rc0`, raw IR transmitter); 38 kHz / 33% NEC frame TX completed cleanly (268/268 bytes, 68.0 ms expected -> 70.2 ms actual, 0 errors, `984000.spi` returns to `suspended`); no IR receiver available to verify optical output |

## infiniti: OnePlus 15 (SM8850)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-13, devices-1, probe | The shared image from slot A: `boot_a` and `init_boot_a` written, the root on a `denial` partition beside Android's `userdata`; slot-success marks slot A (README: Booting) |
| Display | works | 2026-12-21, devices-19, user; 2026-12-17, devices-12, user; 2026-12-13, devices-1, user | AA601, DSI command mode with DSC 1.2, at 60, 90, 120, 144 and 165 Hz, each checked; Denial runs it at 120 Hz. At 60, 90 and 120 Hz a static picture is refreshed at 1 Hz (linux-perpetua#172). Always-on display in the panel's low power mode at its high or low level, with or without its ultra low power state (`ambient_brightness`, `ambient_low_power`), about 76 mW above a dark panel with both (linux-perpetua#172), through system suspend too; no garbage between the bootloader's logo and the first frame |
| Brightness | works | 2026-12-17, devices-12, user; 2026-12-13, devices-1, user | 16-bit DCS brightness, 1 to 4094; above 3515 is the high brightness range (linux-perpetua#172) |
| Wake from screen off | works | 2026-12-13, devices-1, user | Double tap wakes it too |
| GPU | works | 2026-12-13, devices-1, user | Adreno 840, freedreno and Turnip; Denial renders on it |
| Touch | works | 2026-12-13, devices-1, user | Synaptics S3910 |
| Keys | works | 2026-12-13, devices-1, user | Power, volume up and down, the Plus key (KEY_PROG1) |
| Haptics | works | 2026-12-14, devices-4, user | The PMIH0108 LRA through the haptics module (`qcom-spmi-haptics`, linux-perpetua #116); hapticd finds it as the built-in actuator |
| Storage | works | 2026-12-13, devices-1, probe | UFS |
| USB device | works | 2026-12-13, devices-1, probe | SSH over USB, USB 3 |
| USB host | works | 2026-12-13, devices-1, user | A dock with and without its own power, USB devices on it |
| Video out (USB-C) | works | 2026-12-13, devices-1, user | DisplayPort alt mode through a dock, after replugging too |
| Charging | works | 2026-12-14, devices-4, probe | USB-PD through the battery manager, the charge held at the threshold in the host (linux-perpetua #102) |
| Wireless charging | works | 2026-12-21, devices-19, user | The NU1669 receiver charges the phone on a Qi pad, and laying it on the pad wakes it from suspend |
| Reverse wireless charging | works | 2026-12-21, devices-19, user | The NU1669 transmits through the coil to a device laid on the back, the boost from the charger firmware (linux-perpetua); `tx_enable` in sysfs only, no switch in Denial |
| Battery | works | 2026-12-14, devices-4, probe | Level, status and threshold from the battery manager (linux-perpetua #102) |
| Wi-Fi | works | 2026-12-13, devices-1, probe | WCN7860, ath12k |
| Bluetooth | works | 2026-12-13, devices-1, probe | WCN7860 with the stock Brahma patch (`.tlv`) and NVM; the bootloader passes no address and radio-addr gives the controller one |
| Speakers | works | 2026-12-16, devices-10, user | Two TFA9865 behind NXP's TFA DSP speaker protection on the ADSP, configured from the stock ACDB; tfadsp-calibration gives it the factory speaker resistance from persist, which the kernel keeps across playbacks with linux-perpetua #166 |
| Microphones | works | 2026-12-16, devices-10, user | WCD9395's AMIC1 and AMIC5 |
| Headphone jack | none | | |
| Mobile data | partial | 2026-12-13, devices-1, user | Works through dmail on the board kernel; waits for linux-perpetua #144 and the phone's modem PR |
| SMS | partial | 2026-12-13, devices-1, user | Works through dmail on the board kernel; waits for linux-perpetua #144 and the phone's modem PR |
| Calls | partial | 2026-12-13, devices-1, user | Work through dmail on the board kernel; wait for linux-perpetua #144 and the phone's modem PR |
| Call audio | partial | 2026-12-16, devices-10, user | Earpiece, speaker and two microphones (Fluence Endfire) through the voice profile; waits for the phone's modem PR (#55) |
| VoLTE | partial | 2026-12-13, devices-1, user | Works on the board kernel; waits for linux-perpetua #144 and the phone's modem PR |
| GNSS | partial | 2026-12-13, devices-1, user | Works through dmail on the board kernel; waits for linux-perpetua #144 and the phone's modem PR |
| NFC | works | 2026-12-21, devices-19, user, probe | NXP SN220T on `nxp-nci` (linux-perpetua #153); neard starts by itself and its poll loop activates NFC-A tags: a contactless card answers neard's ISO-DEP commands. Not yet: reading and writing an NDEF tag (untested, no tag at hand), MIFARE Classic contents (a key fob activates, its sectors need NXP's own commands), a switch in Denial |
| Camera | works | 2026-12-31, `75caa529bfc2` + linux-perpetua#370 (integration), user, probe | Preview, photos and autofocus on IMX906, OV50D40, S5KJN5 and IMX709 with stock colour profiles. Vulkan DMA-BUF preview on Adreno 840. Video records and plays, but the audio track was mostly silent. |
| Video decode | works | 2026-12-31, `75caa529bfc2` + linux-perpetua#370 (integration), probe | Iris decoded H.264 and HEVC through V4L2. All 60 frames of each 720p clip matched software decoding byte for byte. |
| Rotation | works | 2026-12-21, devices-19, user | ADSP sensors through steinerd; Denial turns the screen with the phone |
| Light and proximity | works | 2026-12-21, devices-19, user | ADSP sensors through steinerd, light from wise_rgb: the brightness follows the room, the screen goes dark at the ear in a call |
| Compass and gyroscope | works | 2026-12-21, devices-19, user | ADSP sensors through steinerd |
| Fingerprint | partial | 2026-12-14, devices-4, user | Goodix ultrasonic behind OPLUS UFF in QTEE: enrollment and unlock through fprintd on the board kernel; waits for linux-perpetua #143 and the phone's fingerprint PR |
| Suspend | partial | 2026-12-13, devices-1, probe | Deep sleep (PSCI SYSTEM_SUSPEND) suspends and resumes; s2idle hangs; CX and DDR never collapse |
| Cooling | partial | 2026-12-13, devices-1, user | Works on the board kernel: the SoC zones from 105 °C; the XO, skin and board thermistors with stock's zones, the board stepping the CPUs and the GPU down in stock's gears from 43 °C; the USB connector cooled through the charger's input limit; the PMICs' temperature alarms and the battery current limiting monitors. The PMIC and SoC parts are in linux-perpetua (#102, #116); the thermistors and the board stepping wait for #145 |
| Denial | works | 2026-12-13, devices-1, user | On the shared image, Turnip |
| Native apps | works | 2026-12-13, devices-1, user |  |
| Android apps | works | 2026-12-13, devices-1, user | Droidloom |
| NPU (CDSP) | works | 2026-12-14, devices-4, probe | The kernel boots the CDSP with the ADSP from the stock `modem_a` (`cdsp.mdt`, linux-perpetua #116); cdsprpcd attaches with the stock shells from `dsp_a`. Upstream FastRPC's calculator, hap_example and multithreading tests passed on an unsigned process on the board kernel |

## hawao: Motorola Moto G42 (SM6225)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-28, 7.4.0-devices1-hawao, user | The shared image on `userdata`, from slot A: boot_a holds the kernel, the early userspace and the tail, vendor_boot_a stays as the factory package ships it (`devices/hawao`) |
| Display | works | 2026-12-28, 7.4.0-devices1-hawao, user | Visionox VTDR6110C over DSI |
| Brightness | works | 2026-12-28, 7.4.0-devices1-hawao, user | DSI backlight (0 to 2047) |
| Wake from screen off | ? |  |  |
| GPU | works | 2026-12-28, 7.4.0-devices1-hawao, user | Adreno 610: freedreno, turnip. The GPU levels vote DDR as stock's bus-max. Denial's composer is register-bound here (half the bigger Adrenos' register file): 43.6 ms a frame scrolling Settings on denial main, 17.0 ms with its shaders specialized for the A610 (denial `stagecraft-a610`) |
| Touch | works | 2026-12-28, 7.4.0-devices1-hawao, user | FT5x06-compatible |
| Keys | works | 2026-12-28, 7.4.0-devices1-hawao, user | Power (pm8941_pwrkey), volume down (pm8941_resin), volume up (gpio-keys) |
| Haptics | works | 2026-12-18, 7.3.7+, user | gpio-vibrator (gpio25); a force-feedback rumble buzzes. Taps last at least 38 ms (hapticd `min_duration_ms`): shorter ones barely move the motor (stock plays 50 ms or more) |
| Storage | works | 2026-12-28, 7.4.0-devices1-hawao, user | UFS; powered down in suspend as stock (spm level 5). The home and the phone's own folders (`folders.d`) are encrypted with fscrypt (`phonewave-encryption`), sealed under TrustZone's Keymaster 4.1 (`keymint=qcom-qseecom`, `keymaster64` over `/dev/qseecom_app`) and Argon2id of the lock PIN (`qseecom-gatekeeper`, 30 s from the fifth wrong PIN in the selftest); set up on an installed phone, opened with the PIN after a restart, also after changing the PIN. Contents go through the UFS ICE: `fscrypt: AES-256-XTS using blk-crypto (native)`. Not checked: unlocking with the recovery key, Droidloom's data |
| USB device | works | 2026-12-07, 7.3.7+, probe | SSH over USB |
| USB host | not started |  | dwc3 is peripheral-only in the device tree and nothing switches VBUS on (the SGM41542's boost); the TUSB320-compatible SGM7220 reports a host cable |
| Video out (USB-C) | none |  |  |
| Charging | partial | 2026-12-05, 7.3.7+, user | Motorola's policy on the SGM41542 (kernel): 4.45 V, steps at 85 %, sleep while charging with a 70 s heartbeat. At most 1 A, 5 V only: no fast charging yet |
| Battery | works | 2026-12-07, 7.3.7+, probe | SM5602 fuel gauge |
| Wi-Fi | works | 2026-12-28, 7.4.0-devices1-hawao, user | WCN3988, ath10k; its firmware runs on the modem, which dmail's `modem-setup` starts (associated about 23 s after boot) |
| Bluetooth | works | 2026-12-28, 7.4.0-devices1-hawao, user |  |
| Speakers | works | 2026-12-06, 7.3.7+, user | AW88261, through the Moto G42 UCM profile, S16LE |
| Microphones | works | 2026-12-05, 7.3.7+, probe | Bottom and top microphones (loopback tone test) |
| Headphone jack | partial | 2026-12-06, 7.3.7+, user | Playback and plug detection, switching both ways; the headset microphone records only noise |
| Mobile data | works | 2026-12-28, 7.4.0-devices1-hawao, user | dmail with `qmap = "v4"` (IPA v4.2): Movistar 4G, DNS through the carrier, 5 MB down at 1.2 MB/s, 1 MB up at 72 kB/s |
| SMS | works | 2026-12-28, 7.4.0-devices1-hawao, user | dmail |
| Calls | works | 2026-12-28, 7.4.0-devices1-hawao, user | dmail, started at boot from the tail's `dmail/device.toml`: the SIM unlocks, the phone registers, and outgoing and incoming calls connect, with sound both ways (5 minute call on 3G) |
| Call audio | works | 2026-12-18, 7.3.7+, user | callaudio switches to the VoiceCall profile and holds its `CallPCM` (VoiceMMode1, `hw:0,3`), which starts the kernel's q6voice path. Earpiece with the bottom microphone, loudspeaker with the top one; needs the kernel's aw88261 start at unmute and the mono-only TX channel info, and callaudio skipping unavailable profiles. Mute (`VoiceMMode1 Capture Switch`) and volume not confirmed yet |
| VoLTE | not started |  |  |
| GNSS | not started |  |  |
| NFC | not started |  | Stock has it (khaje-hawao-nfc-overlay); no NFC device on perpetua |
| Camera | partial | 2026-12-28, 7.4.0-devices1-hawao, user | Main S5KJN1 4080x3072 and front Hi-1634Q 2320x1740 in the Camera app through braun, both untuned. The front sensor is Quad Bayer: its 4640x3480 mode would need a remosaic. The main camera focuses through its DW9800V, silently, between the factory's points (devices57-hawao, user; older kernels click when the camera opens); over the motor's whole travel the lens knocks on its stops. The other two rear cameras not yet |
| Video decode | works | 2026-12-28, 7.4.0-devices1-hawao, user | Venus (`qcom,sm6225-venus`, AR50_LITE) with the phone's own signed `venus.mdt` in the tail: H.264, HEVC and VP9 at 1080p decode bit-exact against software through FFmpeg's v4l2m2m decoders, looped too, H.264 at about 70 fps. Vector5 plays YouTube on it without settings. mpv needs `hwdec=v4l2m2m` (`auto-safe` stays on software): 3.2 s of CPU time instead of 7.5 s for a 4 s H.264 clip. Up to 1920x1088, no AV1. Idle, the codec suspends. No encoder: this firmware (VIDEO.VE.6.0-00051) encodes only with secure buffers. Not checked: sleep with a video open, long playback |
| Rotation | works | 2026-11-29, user | ADSP sensors through hexagonrpcd and libssc; steinerd rotates |
| Light and proximity | works | 2026-11-29, probe | Come up through hexagonrpcd and libssc |
| Compass and gyroscope | works | 2026-11-29, probe | Come up through hexagonrpcd and libssc |
| Fingerprint | works | 2026-12-28, 7.4.0-devices1-hawao, user | The Chipone side sensor; the Egistec one some units have does not work yet. Through TrustZone's `fngap64` and `chipone-worker`: a finger added in Settings, matches in about 0.2 s. The PIN is in TrustZone's Gatekeeper (`gatekeeper=qseecom`), which adding a finger needs. Another touch is refused, and the finger stays after a restart, where it waits for the first PIN with the encrypted folders. Deleting and suspend not checked yet |
| Suspend | partial | 2026-12-28, 7.4.0-devices1-hawao, user | Deep sleep, the kernel's default. Denial suspends the phone when idle ("Sleep when idle", with `suspendMode` `deep`), now that the boot tail allows it (`systemd/sleep.conf.d/70-phone-sleep.conf`): 2 of 2 unplugged on 7.3.10-devices51-hawao, 101 s and 16 min, `vmin` for about 97% of the time asleep, woken by the power key; Wi-Fi is back within a second. An incoming call wakes it. Not checked: an SMS while it sleeps, alarms, a whole night, s2idle |
| Cooling | works | 2026-12-07, 7.3.7+, probe | No fan: the CPU clusters, GPU and Wi-Fi throttle at their trips (90 and 95 C for the CPUs) |
| Denial | works | 2026-12-28, 7.4.0-devices1-hawao, user |  |
| Native apps | works | 2026-12-07, 7.3.7+, user | Settings |
| Android apps | works | 2026-12-28, 7.4.0-devices1-hawao, user | Droidloom |
| Torch | works | 2026-12-28, 7.4.0-devices1-hawao, user | OCP81373 on the camera control bus, which it shares with the front camera; needs the cameras' LDO7 |

## ai2202: ASUS Zenfone 9 (SM8475)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | `boot_a` + `vbmeta_a` (`rollback_index = 0`), bootloader locked; slot B keeps stock Android |
| Display | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | Samsung AMS592YP01, 1080x2400 at 120 Hz, DSI command mode with DSC 1.1 |
| Brightness | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | 16-bit large-DCS brightness |
| Wake from screen off | works | 2026-12-16, PERP-0004 (7.3.7), user | Power key |
| GPU | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | Adreno 730 |
| Touch | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | FocalTech FT3658U (`focaltech,ft3518`) |
| Keys | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | Power, volume up and down |
| Haptics | not started | | PM8350B SWR haptics (`0217:f001` on `swr1`), no driver yet |
| Storage | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | UFS |
| USB device | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | SSH over USB NCM (`peripheral`, high-speed) |
| USB host | not started | | `dr_mode = "peripheral"`; no `usb-role-switch` or `pmic_glink` connector graph yet |
| Video out (USB-C) | not started | | QMP USB3/DP PHY not enabled |
| Charging | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | Through ADSP `pmic-glink`; bypass charging (`inhibit-charge`) and host thresholds await a follow-up kernel PR |
| Battery | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | `qcom-battmgr` |
| Wi-Fi | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | WCN6855 (QCA6490), `ath11k` |
| Bluetooth | works | 2026-12-20, PERP-0007-CHG (7.3.7), probe | WCN6856 (`hci_qca`); `radio-addr-bluetooth.service` assigns `hci0` its public address |
| Speakers | works | 2026-12-16, PERP-0004 (7.3.7), user | Two WSA883x amplifiers on `swr0` (`qcom,no-clock-stop`); runtime suspend and deep suspend verified; no speaker protection |
| Microphones | works | 2026-12-16, PERP-0003 (7.3.7), probe | WCD938x TX on `swr2` |
| Headphone jack | works | 2026-12-16, PERP-0003 (7.3.7), user | 3.5 mm jack via WCD938x MBHC |
| Mobile data | works | 2026-12-21, PERP-0007-CHG (7.3.7), probe | Modem + IPA v5.1 (`rmnet_ipa0`, QMAP v5, `dpm` `rx=2, tx=23`) via `dmail`; bidirectional RX/TX and clean IPA runtime suspend verified |
| SMS | untested | | |
| Calls | untested | | |
| Call audio | not started | | Voice DSP DAI links wait on a follow-up kernel PR |
| VoLTE | untested | | |
| GNSS | untested | | |
| NFC | not started | | |
| Camera | not started | | SM8475 CAMSS and sensor drivers wait on a follow-up kernel PR |
| Video decode | not started | | SM8450/Iris video support awaits a follow-up kernel PR |
| Rotation | works | 2026-12-21, PERP-0007-CHG (7.3.7), user | SLPI (`icm4x6xx`) via `hexagonrpcd@sdsp` and `steinerd` (default `+y` top edge) |
| Light and proximity | works | 2026-12-20, PERP-0007-CHG (7.3.7), probe | SLPI (`tmd2755`) via `hexagonrpcd@sdsp` and `steinerd` |
| Compass and gyroscope | works | 2026-12-20, PERP-0007-CHG (7.3.7), probe | `steinerctl list` reports `icm4x6xx` gyro and `AF6133E` magnetometer |
| Fingerprint | not started | | Goodix GF3626 behind QTEE |
| Suspend | partial | 2026-12-16, PERP-0004 (7.3.7), user | Deep sleep (`PSCI SYSTEM_SUSPEND`) sleeps cleanly; CXSD/AOSD do not collapse yet |
| Cooling | untested | | |
| Denial | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | Denial shell (`deniald`), `dmail` and `hexagonrpcd` running on `denial-mobile-2026.12.06` |
| Native apps | works | 2026-12-17, PERP-0006-DENIAL (7.3.7), user | |
| Android apps | partial | 2026-12-17, PERP-0006-DENIAL (7.3.7), probe | Droidloom cell boots cleanly with `adsp-rpc-remote-heap` `no-map` (zero external aborts); interactive app testing pending |

## liuqin: Xiaomi Pad 6 Pro (SM8475)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-20, 7.3.7+, probe | Shared Phonewave root on `denial` (`sda36`); the boot image carries kernel, legacy-lz4 early userspace and the erofs tail on the stock version 4 header and unsigned AVB footer; `boot/tail/stock-firmware.conf` binds the booted slot's stock `modem` partition at `qcom/sm8475/liuqin/dsp` for ADSP/CDSP/SLPI firmware |
| Display | works | 2026-12-20, 7.3.7+, probe | Novatek NT36532, 1800x2880 at 120 Hz over bonded dual-DSI DSC. The bootloader splash framebuffer remains until MSM DRM takes over |
| Brightness | works | 2026-12-20, 7.3.7+, probe | KTZ8866 backlight (`/sys/class/backlight/ktz8866-backlight`, 0 to 2047); the panel's external VSP/VSN rails are enabled by the device tree |
| Wake from screen off | works | 2026-12-20, 7.3.7+, probe | Power key (`pmic_pwrkey`); the device tree also exposes the hall switches as `SW_LID` and `SW_TABLET_MODE` |
| GPU | works | 2026-12-20, 7.3.7+, probe | Adreno 730; zap shader `qcom/sm8475/liuqin/a730_zap.mbn` and SQE/GMU firmware in the tail |
| Touch | works | 2026-12-20, 7.3.7+, probe | Novatek NT36532 TDDI on SPI4 (`novatek,NVT-ts-spi`), touchscreen and gesture input devices registered |
| Keys | works | 2026-12-20, 7.3.7+, probe | Power key (`pmic_pwrkey`), volume down (`pmic_resin`), volume up (PM8350 GPIO) |
| Haptics | none | | No vibration motor |
| Storage | works | 2026-12-20, 7.3.7+, probe |  |
| USB device | works | 2026-12-26, 7.4.0-liuqin-fix8, probe | High-speed peripheral with USB networking and SSH |
| USB host | not started | 2026-12-26, 7.4.0-liuqin-fix8, probe | Peripheral-only on v7.4. A USB mouse worked on the earlier dual-role 7.3.7+ test kernel |
| Video out (USB-C) | untested | | DisplayPort alternate mode remains unverified |
| Charging | works | 2026-12-20, 7.3.7+, probe | `qcom_battmgr` over PMIC GLINK reports the USB charger and battery |
| Battery | works | 2026-12-20, 7.3.7+, probe | `qcom_battmgr-bat`, `M81_8600mah`; reports capacity, voltage, current, temperature and health |
| Wi-Fi | works | 2026-12-20, 7.3.7+, probe | WCN6855 (QCA6490) on PCIe0 with ath11k; firmware in the tail, interface `wlp1s0` |
| Bluetooth | works | 2026-12-20, 7.3.7+, probe | WCN6855 on UART20 (`qcom,wcn6855-bt`) |
| Speakers | works | 2026-12-20, 7.3.7+, probe | Four CS35L41 with `cs35l41-protection` loading the stock protection DSP and the unit's persist CAL_R; the UCM `HiFi` (stereo) and `HiFi Quad` (4.0) profiles wait for `/run/liuqin-speakers/ready` |
| Microphones | works | 2026-12-20, 7.3.7+, probe | WCD9380 AMIC1 on ADC1 over SoundWire to `TX_CODEC_DMA_TX_3`; UCM provides the `Mic` capture device |
| Headphone jack | none | | No 3.5 mm jack; MBHC thresholds are present only to keep WCD938x initialization quiet |
| Mobile data | none | | Wi-Fi tablet |
| SMS | none | | Wi-Fi tablet |
| Calls | none | | No cellular modem |
| Call audio | none | | No cellular modem |
| VoLTE | none | | No cellular modem |
| GNSS | none | | No GNSS device |
| NFC | none | | No NFC device |
| Camera | works | 2026-12-20, 7.3.7+, probe | Rear S5KJN1 4080x3060 with GT9764 focus and front IMX596 2592x1952 through CAMSS/IFE680; braun has mount corrections and module-specific white balance, colour matrices and lens shading |
| Video decode | works | 2026-12-20, 7.3.7+, probe | Iris2 decoder `/dev/video3` (encoder `/dev/video4`) with `vpu20_4v.mbn` in the tail |
| Rotation | works | 2026-12-20, 7.3.7+, probe | steinerd reads the SLPI sensor core (bmi3x0 accelerometer and gyroscope); orientation is reported, with no `steinerd/top` override |
| Light and proximity | partial | 2026-12-20, 7.3.7+, probe | tcs3701 ambient light through steinerd; no proximity (`HasProximity=false`), as on a tablet |
| Compass and gyroscope | partial | 2026-12-20, 7.3.7+, probe | Gyroscope from bmi3x0 is offered by steinerd; no compass is exposed (`HasCompass=false`) |
| Fingerprint | in progress | 2026-12-24, 7.3.7+, user | Worked in the owner's test build; `main` does not have its `fpc-qsee` worker yet (pull request 125), so there is no reader until that lands. FPC1264 through QSEECOM and `fpc-qsee-resident.service`: `qseecom-secure-storage` serves the FPC file listeners (0xa/0x7000), `qseecom-gatekeeper` holds the lock PIN, and the `fpcliu` TA is bound from the stock `modem` partition. Settings enrolls and `fprintd-verify` matches; templates persist in `/var/lib/phonewave-fingerprint/fpc/user_0.db` |
| Suspend | partial | 2026-12-23, 7.3.7+, user | s2idle (`mem_sleep_default=s2idle`): power-key suspend/resume works; RTC-woken cycles resume with USB gadget and Wi-Fi back, but an intermittent `ufs_phy_gdsc status stuck at 'off'` GDSC warning remains on resume (about 1 in 5 cycles, with or without `RETAIN_FF_ENABLE`, `POLL_CFG_GDSCR` or `ACTIVE_WAKEUP`; UFS `no_phy_retention` makes suspend fail with `alarmtimer.0.auto` -16). Power use not measured |
| Cooling | works | 2026-12-23, 7.3.7+, probe | All 13 CPU thermal zones and both GPU zones have passive cooling maps and 250 ms passive polling; GPU cooling (`devfreq-3d00000.gpu`) caps 900 to 862 MHz at 86 C and 815 MHz at 90 C. CPU cooling (`cpufreq-cpu0/4/7`) verified with `emul_temp`: cpu0-thermal at 91/96 C drives `cooling_device0` to states 1/2 and caps policy0 to 1920/1804.8 MHz; cpu7-middle-thermal at 96 C drives `cooling_device2` to state 1 and caps policy7 to 2995.2 MHz; all return to 0 when the emulated temperature is cleared |
| Denial | works | 2026-12-20, 7.3.7+, probe | Denial is installed and running on the shared system |
| Native apps | works | 2026-12-20, 7.3.7+, probe | Native applications start on Denial |
| Android apps | works | 2026-12-20, 7.3.7+, user | Droidloom Android apps run normally on the tablet |
| Flashlight | works | 2026-12-20, 7.3.7+, probe | PM8350C LED controller exposes `white:flash` (`leds-qcom-flash`) |
| Pen | works | 2026-12-20, 7.3.7+, user | Novatek NT36532 pen input (`NVTCapacitivePen`) works with a stylus |
| Keyboard cover | untested | 2026-12-20, 7.3.7+, probe | Nanosic WN8030 keyboard bridge enumerates Keyboard, Consumer, Mouse and Touch input devices; key and touchpad use has not been verified (no keyboard to test with) |

## dodge: OnePlus 13 (SM8750)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-26, devices-1, probe | Native UFS boot (`7.4.0-devices1-dodge`) from `sda16` + `boot_b` EROFS tail (`sde48`) + `modem_b` (`sde42`). `ARB=1` fuse blown; `slot-success` kept off, `[boot]` omitted from `device.toml` |
| Display | works | 2026-12-26, devices-1, user | AA569 (`oneplus,dodge-aa569-dsc`), 1440x3168 DSI command mode with DSC 1.2 at 60, 90, and 120 Hz (`1.36224 GHz/lane` bit clock) |
| Brightness | works | 2026-12-26, devices-1, user | 16-bit large-DCS brightness with 26-point gamma-2.2 LUT (`0..1000` -> DBV `0..3515`); `actual_brightness` returns cached level with no DSI I/O |
| Wake from screen off | works | 2026-12-26, devices-1, user | Power key; clean `screen=off -> screen=on` transitions |
| GPU | works | 2026-12-26, devices-1, probe | Adreno 830 (`gen80000_*` + `gen80000_zap.mbn`, Mesa 27.0-devel) |
| Touch | works | 2026-12-26, devices-1, user | Synaptics S3910 on SPI4 (`14399x31679`, 10 objects) |
| Keys | partial | 2026-12-26, devices-1, user | Power, volume up and down work; AK09970 alert slider emits `EV_ABS/ABS_SND_PROFILE` (no userspace consumer yet) |
| Haptics | works | 2026-12-26, devices-1, user | PMIH0108 LRA (`qcom-spmi-haptics`), verified with `hapticd` |
| Storage | works | 2026-12-26, devices-1, probe | Native UFS rootfs on `sda16` (`24G` ext4); hardware KeyMint/fscrypt encryption not enabled yet |
| USB device | works | 2026-12-26, devices-1, probe | SuperSpeed (`5000M`) in both cable orientations with `orientation-gpios` (GPIO 61); SSH over USB NCM |
| USB host | works | 2026-12-26, devices-1, probe | Cold passive OTG hub VBUS bring-up and Host->Peripheral recovery under `oneplus,allow-otg-vbus`; PD pass-through guard untested |
| Video out (USB-C) | partial | 2026-12-26, devices-1, probe | `wcd_usbss` SBU mux and `mdss_dp0` AltMode enabled; DP AltMode untested on external monitor |
| Display audio (USB-C) | untested | | `MultiMedia4` (`hw,3`) DP audio sink exposed as `External display` (`priority.session=1500`); pending live external monitor test |
| Charging | works | 2026-12-26, devices-1, probe | Passive cable charging handled by ADSP firmware (`qcom_battmgr` over PMIC GLINK); `oneplus,read-only` disables Linux charger control writes (active charging / SuperVOOC not enabled yet) |
| Battery | works | 2026-12-26, devices-1, probe | Read-only telemetry via ADSP `pmic_glink`/`qcom_battmgr` (`status`, `capacity`, `voltage_now`, `current_now`, `temp`, `usb/online`, `wls/online`) |
| Wi-Fi | works | 2026-12-26, devices-1, probe | WCN7860 (`peach`, `pci17cb,110e`), `ath12k` (`wlp1s0`) |
| Bluetooth | works | 2026-12-26, devices-1, user | WCN7860 (`hci_qca` on UART14), `hci0` powered with public address |
| Speakers | works | 2026-12-26, devices-1, user | 2x AW88461 on `SECONDARY_MI2S_RX` (`FL=Top`, `FR=Bottom`); capped at `959` (`-6 dB` under stock tuning's `1023`) without DSP speaker protection |
| Microphones | works | 2026-12-26, devices-1, user | WCD939x TX on `swr2`; `HiFi.conf` sets explicit `Device 1` on all four `SplitPCMDevice` capture blocks, `Mic1` `ADC1 Volume 10` and `TX_DEC0/1 Volume 96` |
| Headphone jack | untested | | USB-C analog (WCD9395 HPH); no 3.5 mm jack |
| Mobile data | works | 2026-12-28, v4-voice, user | `dmail` with `[data]` endpoints, `10-wait-ipa.conf`, and modem/IPA firmware hashes |
| SMS | untested | | Not yet verified live |
| Calls | works | 2026-12-28, v4-voice, user | Outgoing/incoming voice calls via `dmail` and `VoiceCall.conf` |
| Call audio | works | 2026-12-28, v4-voice, user | Earpiece (`Receiver` at `1023`) and Speakerphone (capped at `959`) with `voice.toml` (stock `0xAD00000F` TX Fluence) and `audio-pd=adsp` |
| VoLTE | works | 2026-12-28, v4-voice, user | `dmail` `[ims]` enabled and verified on `v4` |
| GNSS | partial | 2026-12-28, v4-voice, probe | XTRA loaded; outdoor fix not logged |
| NFC | works | 2026-12-26, devices-1, user | NXP SN220T on `&i2c0` (`nxp-nci-i2c`, `nfc0` + `neard`) |
| Camera | not started | | `front-camera.json` calibrated for `AA569` (`1440x3168`, `center_x=720`, `center_y=80`); `braun` deferred |
| Video decode | untested | | Iris VPU 3.5 (`/dev/video0`, `/dev/video1`) with `vpu35_4v.mbn` |
| Fingerprint | not started | | |
| Suspend | partial | 2026-12-28, v4-voice, probe | Shallow `s2idle` / `domain_ss3` stripped |
| Cooling | untested | | |
| Denial | works | 2026-12-26, devices-1, user | Denial shell running |
| Native apps | works | 2026-12-26, devices-1, user | |
| Android apps | untested | | |

## rmx2061: Realme 6 Pro (SM7125)

| Feature | Status | Tested | Notes |
| --- | --- | --- | --- |
| Boot | works | 2026-12-30, devices-8-rmx2061, user | Non-A/B 64 MiB `boot` (header v2 gzip + init_boot ramdisk + `--dtb` `-@` loader DTB + compressed erofs tail); root on `userdata`; always `fastboot flash boot` + `fastboot reboot` (never `fastboot boot`/`continue`) |
| Display | works | 2026-12-30, devices-8-rmx2061, user | JDI NT36672C 1080x2400 at 90 Hz over DSI C-PHY (`dsi_phy_10nm` calculated C-PHY timings, ESD check `0x9c`); `front-camera.json` (162, 71.5, radius 97) and `screen-corners.json` (radius 56) verified live (non-round dual-camera pill height tracked in denialwm/denial#610) |
| Brightness | works | 2026-12-29, devices-6-rmx2061, user | PM6150L WLED (2 strings) |
| Wake from screen off | works | 2026-12-29, devices-6-rmx2061, user | Power key and fingerprint sensor |
| GPU | works | 2026-12-29, devices-6-rmx2061, user | Adreno 618 Turnip Vulkan (`gles_frames=0`), `a615_zap.mbn` + `a618_gmu.bin`/`a630_sqe.fw` from stock partitions |
| Touch | works | 2026-12-29, devices-6-rmx2061, user | Novatek NT36672C in-cell SPI (`novatek,nt36xxx-spi`), stripped `novatek_nt36672c_jdi_fw.bin` in tail |
| Keys | works | 2026-12-29, devices-6-rmx2061, user | Power, volume up (PM6150 resin), volume down (gpio117) |
| Haptics | works | 2026-12-31, devices-11-rmx2061, probe | PM6150 LDO ERM (`pm8xxx_vib_ffmemless`, `hapticd`, `min_duration_ms = 35`); fixed `pm8xxx-vibrator` `pmi632` high-byte shift, mask clear, and `3544 mV` clamp; verified live via `hapticd` (`35 ms`–`400 ms` at `0.8`–`1.0` intensity) and Droidloom vibrator HAL |
| Storage | works | 2026-12-29, devices-6-rmx2061, user | UFS; TrustZone PIN via `qseecom-gatekeeper-offsets` (`gatekeeper=qseecom-offsets`, `secure-storage=qseecom`) with authenticated RPMB commits; Android 11 `keymaster64` does not implement KeyMint (`keymint` omitted) |
| USB device | works | 2026-12-30, devices-8-rmx2061, user | USB networking and SSH (`10.77.71.2`) via `pm6150_typec` OTG role-switch |
| USB host | untested | | `pm6150_typec` + `pm6150_vbus` + `usb-role-switch` wired (`dr_mode = "otg"`); host peripheral untested |
| Video out (USB-C) | none | | |
| Charging | works | 2027-01-02, devices-12-rmx2061, probe | PM6150 SMB5 (`qcom_pm8150b_charger`) + `pm6150_typec` USB-C PD (`5 V / 3 A` 15 W fixed PDO with `qcom,hvdcp-disable` to stay below the 1-cell board's 5.8 V VBUS OVP, hardware JEITA disabled in favor of `bq27421-0` temperature JEITA so `health=Good` and `3 A` FCC work, `pm6150-thermal` throttling); `power_supply_register_extension` exposes `charge_behaviour` (`inhibit-charge` bypass verified) and `charge_control_{start,end}_threshold` on `bq27421-0` for UPower and Denial |
| Battery | works | 2026-12-30, devices-8-rmx2061, probe | TI BQ27421 fuel gauge (`4210 mAh` / `16293 mWh`, live charging/UPower verified) |
| Wi-Fi | works | 2026-12-29, devices-6-rmx2061, user | WCN3990 (`ath10k`), 5 GHz 80 MHz (`firmware-5.bin` + `board-2.bin` in tail) |
| Bluetooth | works | 2026-12-29, devices-6-rmx2061, probe | WCN3990 (`hci0` powered, `qca` firmware from stock `bluetooth` partition) |
| Speakers | works | 2026-12-31, devices-11-rmx2061, probe | Mono TFA9874 on `TERT_MI2S_RX` (`MultiMedia1`, `hw:0,0`) and WCD9375 earpiece on `RX_CODEC_DMA_RX_0` (`MultiMedia2`, `hw:0,1`) via 4-PCM `Realme-rmx2061` UCM2 (`S16LE`, 48 kHz, headroom 1024); `Earpiece` also exposed in `HiFi` at priority 50 (conflicting with `Headphones`) for out-of-call testing; both verified acoustically through PipeWire (including post-`s2idle` resume with `qcom,no-clock-stop`) |
| Microphones | works | 2026-12-30, devices-8-rmx2061, probe | WCD9375 bottom/primary `AMIC1` (`ADC0`, `Mic1`, 1733x 1 kHz SNR) and top/secondary `AMIC3` (`ADC2`/`INP3` via `TX SWR_ADC2`, `Mic2`, 2510x 1 kHz SNR) on `TX_CODEC_DMA_TX_3` (`MultiMedia3`, `hw:0,2`), both verified through PipeWire |
| Headphone jack | untested | | 3.5 mm jack via WCD9375 (`Headphone Jack` / `Mic Jack` registered, UCM2 `Headphones`/`Headset` routes wired on `hw:0,1`/`hw:0,2`, analog plug-in untested) |
| Mobile data | untested | | `dmail` ready (`qmap = "v4"`, `rx = 1`, `tx = 9`); `rmtfs` serves `oppostanvbk`/`oppodycnvbk` read-only and synthesizes `/oppo/oem_partion` (159,648 B); live SIM not tested |
| SMS | untested | | `dmail` |
| Calls | untested | | `dmail` |
| Call audio | partial | 2026-12-31, devices-11-rmx2061, probe | `VoiceCall.conf` (`VoiceMMode1` `hw:0,3` `CallPCM`, `Earpiece`/`Speaker`/`Headphones` profiles): fixed `Speaker → Earpiece` mid-call DMA stall (`VoiceMMode1` mixer sequencing) and mono `HPHL`/`HPHR` SoundWire matching; verified initial `Earpiece` and repeated `Speaker ↔ Earpiece` toggles with `VoiceMMode1` held open (353x–1916x 1 kHz SNR, zero SoundWire bus clashes) |
| VoLTE | untested | | `dmail` IMS identity set to Android 11 `RMX2061` / `RKQ1.201112.002` |
| GNSS | untested | | |
| NFC | untested | | |
| Camera | partial | 2026-12-29, devices-6-rmx2061, user | All 6 sensors probed and tuned in `braun` (S5KGW1 64 MP main + BU64253 focus, S5K3M5 13 MP tele + focus, Hi-846 8 MP rear UW, IMX471 16 MP front, GC8054 8 MP front UW, GC2375H 2 MP macro); Denial Camera app works with main rear + autofocus and main front (multi-sensor selector UI pending upstream) |
| Video decode | untested | | Venus (`venus.mbn` from stock partitions) |
| Rotation | works | 2026-12-29, devices-6-rmx2061, probe | ADSP BMI160 accelerometer and gyroscope via `hexagonrpcd@adsp` (`oplus,sensor-devinfo` 3856 B SMEM + PR #27 write paths) and `steinerd` |
| Light and proximity | works | 2026-12-29, devices-6-rmx2061, probe | ADSP STK3A5X ambient light and proximity streaming via `steinerd` |
| Compass and gyroscope | works | 2026-12-29, devices-6-rmx2061, probe | ADSP AK0991X magnetometer (`mag`, `mag_cal` via `oppo mag_fusion`) and BMI160 gyroscope (`gyro`, `gyro_cal`, `gravity`, `rotv`, `game_rv`) streaming via `steinerd` |
| Fingerprint | works | 2026-12-29, devices-6-rmx2061, user | Goodix GF3626 side capacitive sensor via `gf3626-qsee-resident.service` and `fprintd`; TrustZone `goodixfp` unwraps `keymaster64` `0x205` HMAC key for genuine Gatekeeper HAT verification; Settings enrolls (20 touches), templates persist in `/var/lib/phonewave-fingerprint/gf3626-qsee/`, and lock-screen unlock works |
| Suspend | works | 2026-12-29, devices-6-rmx2061, probe | `s2idle` (`AllowSuspend=yes` in `70-phone-sleep.conf`, `runtime-pm-auto` on USB controllers/PHY); `rtcwake -m freeze -s 5` suspends and resumes cleanly with services intact |
| Cooling | untested | | |
| Denial | works | 2026-12-29, devices-6-rmx2061, user | Denial 0.7.12 running on Turnip Adreno 618 Vulkan |
| Native apps | works | 2026-12-29, devices-6-rmx2061, user | Settings, Camera, Sensors verified |
| Android apps | partial | 2026-12-31, devices-11-rmx2061, user | Droidloom 0.1.0-75 (`droidloom-doctor` READY, 0 blockers) runs apps (F-Droid installs work); Android 11 `keymaster64` is Keymaster 4.0 (no OneKeyMint/RKP), so Droidloom uses `keymint-service.nonsecure` and Play Store requires registering `droidloomctl google-id` at `google.com/android/uncertified` |
