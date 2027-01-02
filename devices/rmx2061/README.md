# Realme 6 Pro (rmx2061)

Qualcomm SM7125 (atoll), Adreno 618, 6 or 8 GB RAM, UFS, non-A/B partition
layout. Runs Denial on linux-perpetua from the shared image (`image/`) on
`userdata`, with the kernel, early userspace ramdisk, and compressed erofs
tail packed into the 64 MiB `boot` partition.

## Fastboot rules (critical)

- **NEVER** run `fastboot boot` or `fastboot continue` on RMX2061.
- **ALWAYS** flash and reboot explicitly:

```sh
fastboot flash boot boot-NAME.img
fastboot reboot
```

- Never switch slots or write `dtbo`, `bootbak`, `dtbobak`, `vbmeta`,
  `modemst1`, `modemst2`, `fsg`, `fsc`, `persist`, `oppodycnvbk`,
  `oppostanvbk`, or `opporeserve*`.

## Building `boot.img`

`boot/build-boot.sh` takes a `linux-perpetua-build` release number and an
`init_boot.img` built by `image/init-boot`:

```sh
devices/rmx2061/boot/build-boot.sh N INIT_BOOT [--name NAME]
```

Set `PERPETUA_BUILD`, `PHONEWAVE_KERNEL` and `PHONEWAVE_VAULT`; stock inputs are read only from `$PHONEWAVE_VAULT/rmx2061`.

- Uses `$V/boot.img` (falling back to `$V/stock/boot.img`) as the Android
  header-v2 gzip template.
- Unpacks the ramdisk from `INIT_BOOT` (`unpack_bootimg`).
- Keeps `tail.erofs` small (well inside the 64 MiB `boot` partition): the
  tail carries `boot/tail/stock-firmware.conf`, which bind-mounts `modem`,
  `super/vendor`, `odm`, and `bluetooth` read-only at boot. `build-boot.sh`
  also bundles `ath10k` (`firmware-5.bin`, `board-2.bin`, `board.bin`),
  stripped `novatek_nt36672c_jdi_fw.bin` (0x50-byte header stripped), and
  fallback `goodixfp.*` in top-level `firmware/` so `stock-firmware`
  overlays do not shadow them.
- Passes `--dtb "$LOADER_DTB"` (`sm7125-realme-rmx2061-loader.dtb`, built
  with `-@` so Oplus ABL matches `qcom,msm-id`/`oppo,dtsi_no=19721` and
  applies any dtbo overlay targeting `<&soc>`, then `fdt-handoff` switches to
  the built-in `sm7125-realme-rmx2061.dtb`).
- Guards the 64 MiB `boot` partition limit; vault images are never rewritten,
  so each build needs a fresh name.

## Notes

- **Display**: JDI NT36672C 1080x2400 at 90 Hz over DSI C-PHY.
- **Audio**: `services/audio/ucm/ucm2/Qualcomm/sm7125/Realme-rmx2061/`
  referenced from `conf.d/sm7125/Realme-rmx2061.conf` and
  `51-phone-audio.conf` (`S16LE`, `48000` Hz, headroom `1024`). Uses 4 PCMs
  (`MultiMedia1` TFA9874 speaker, `MultiMedia2` WCD9375 headphones/earpiece,
  `MultiMedia3` bottom/top/headset mics, `VoiceMMode1` `hw:${CardId},3`
  exclusively via `callaudio`).
- **Charging & USB-C**: `pm6150_charger` (`qcom_pm8150b_charger`, 4.4 V /
  3 A with `pm6150-thermal` throttling), `pm6150_typec` (USB-C PD sink/DRP
  and OTG role-switch to `usb_1_dwc3`), `pm6150_vbus`, and `bq27421` fuel
  gauge extended with `charge_behaviour` (bypass charging) and
  `charge_control_{start,end}_threshold`.
- **Camera**: all 6 sensors probed and tuned in `braun` (S5KGW1 64 MP main
  + BU64253 focus, S5K3M5 13 MP tele + focus, Hi-846 8 MP rear UW, IMX471
  16 MP front, GC8054 8 MP front UW, GC2375H 2 MP macro).
- **Modem**: `rmtfs` serves `oppostanvbk`/`oppodycnvbk` read-only from a RAM
  shadow and synthesizes `/oppo/oem_partion` (`rmtfs-realme-nv-backup.patch`).
  `dmail` uses IPA v4.2 (`qmap = "v4"`, `rx = 1`, `tx = 9`).
- **Security & Fingerprint**: `secure-storage=qseecom`,
  `gatekeeper=qseecom-offsets` (Android 11 `keymaster64` uses offsets
  layout; no KeyMint support), Goodix GF3626 side capacitive sensor via
  `gf3626-qsee-resident.service` (`tail-units`, `fingerprint/sensor.conf`).
- **Sensors**: ADSP via `hexagonrpcd@adsp` (`0008`–`0011` PR #27 write paths
  + `boot/tail/hexagonrpcd/persist-registry` opting into `sensors/persist/`
  staging in `/run/hexagonrpcd`, kernel `oplus,sensor-devinfo` 3856-byte
  SMEM item 130).
- **Sleep**: `AllowSuspend=yes` in
  `boot/tail/systemd/sleep.conf.d/70-phone-sleep.conf`,
  `runtime-pm-auto=a600000.usb,a6f8800.usb,88e3000.phy`.
- **Firmware**: `boot/tail/stock-firmware.conf` binds the non-A/B stock
  partitions read-only; large DSP/modem/vendor/bluetooth blobs stay there and
  only tiny non-partition overrides live in the tail.
