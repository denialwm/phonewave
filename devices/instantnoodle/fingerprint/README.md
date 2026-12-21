# IN2010 Goodix G5

The board device tree binds `goodix,g6` to the kernel's `tee-fp` driver.
The native control interfaces are `/dev/tee_fp` and `/dev/tee0`.
Control access alone does not implement fingerprint authentication.

The boot tail's `fingerprint/sensor.conf` selects `g5-qtee`. The resident
loads `firmware/goodix/gfp9608.elf` through the QTEE compatibility loader.
The app opens and lists templates. Its authentication setup uses the
preloaded Keymaster through QSEECOM. The Goodix FS listener reads this
unit's factory files from the calibration service's read-only copies.
Only the native group's templates and authorization file are writable,
in a private directory separate from the factory files.

The sensor and algorithm contribute the two calibration flags checked by
the G5 HAL. This IN2010 enrolled and unlocked with G5. The resident
reloaded the saved template after a full reboot. The kernel compatible
selects the power and reset interface, not the userspace packet format.

GPFS listener 0x7000 has a single owner. The boot tail selects RPMB-only
mode for qseecom-secure-storage so the G5 resident can handle GPFS through
QTEE. The default QSEECOM service on other devices still owns both listeners.
When upgrading from the experimental G6 tail, check the full calibration
list. The calibration service skips a directory that already exists.

Denial starts its enrollment broker when a hardware Gatekeeper serves the
lock PIN. The software PIN handle cannot be used with QSEECOM. Switching
providers requires setting the PIN through the account-password flow on a
system with hardware reset support in both Denial and Phonewave.

The presentation helper uses `/dev/fp_illumination` on the AMB655UV01.
The rectangle in `denial/fingerprint.json` follows LineageOS's instantnoodle
`config_udfps_sensor_props` (centre 546, 1909 and radius 118). The dim layer
uses the panel's `oplus,dsi-fod-brightness` curve with its repeated endpoint
removed. The panel switches to global high brightness. A full-screen
flash was observed on contact despite the dim layer. The transition
and the alignment of the Settings ring still need display validation.

## Vendor interfaces

The B-slot images on this IN2010 have the following chain.

| Image | ELF dependency or reference |
|---|---|
| ODM `lib64/hw/fingerprint.goodix9608_G5.default.so` | `libgf_hal_G5_oplus.so`, HIDL, Binder and ION |
| ODM `lib64/libgf_hal_G5_oplus.so` | `libQSEEComAPI.so`, `libion.so`, `gfp9608`, `/dev/goodix_fp`, `/dev/ion`, OPlus display HBM and finger-press nodes |
| Vendor `lib64/libQSEEComAPI.so` | `libion.so` and `/dev/qseecom` |

The stock HAL relies on QSEECom and modified commands for shared
buffers. The native worker uses the kernel TEE and fingerprint interfaces.
