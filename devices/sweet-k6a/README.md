# Xiaomi Redmi Note 12 Pro 4G (`sweet-k6a`)

Model `2209116AG`, Qualcomm SM7150.

## Hardware notes

- Display: K6 38 0e 0b OLED, 1080x2400 @ 120 Hz
- Touch: Goodix GT9896
- GPU: Adreno 618 (Turnip)
- Audio: WCD9375 with dual FS1815 analog speaker amps (`SpkrTop` on EAR, `SpkrBot` on AUX) and 3.5 mm HPH jack
- Wi-Fi / BT: WCN3990 (`ath10k_snoc`, stock global SKU BDF `bd_k6agl.bin` matched as `Xiaomi-sweet-k6a`)
- Cameras: 5/5 over SM7150 CAMSS (`s5khm2`, `ov16a1q`, `ov02b1b`, `s5k4h7`, `gc02m1`)
- Flash / torch: PM6150L (`leds-qcom-flash`)
- Sensors: ADSP via `hexagonrpcd` + `steinerd` (`+y` top orientation)
- GNSS: ADSP/MPSS via `dmail` + GeoClue
- Fingerprint: side power-key FPC1511 capacitive over QSEE (`fpc-qsee` worker)

## Stock firmware notes

This directory does not ship Xiaomi or Qualcomm firmware blobs.

- **Fingerprint TA:** extract `fpcswt.mbn` from stock `modem_NON-HLOS.bin` (HyperOS `sweet_k6a_global_images_OS1.0.34.0.THGMIXM`) and place it at `firmware/fpc/fpcswt.mbn` in the boot tail. `fpcswe.mbn` lacks `set_token_validation_enabled` required for Linux enrollment, and `fpctuc.mbn` does not match this unit's HWID.
- **Wi-Fi BDF:** pack stock `bd_k6agl.bin` into `board-2.bin` with `variant=Xiaomi-sweet-k6a` (`qmi-board-id=ff,qmi-chip-id=140`) to match the `qcom,ath10k-calibration-variant` property in the device tree.
