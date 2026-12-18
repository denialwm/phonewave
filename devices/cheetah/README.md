# Google Pixel 7 Pro (cheetah)

Google Tensor gs201, Mali-G710, 12 GiB RAM, UFS. The phone runs Arch
Linux on linux-perpetua from slot B, using the shared Phonewave root image
(`image/`) on `userdata`. `boot_b` holds the legacy LZ4 kernel (`Image.lz4`)
with the EROFS modules/firmware/configuration tail appended after it;
`vendor_kernel_boot_b` holds the Phonewave initramfs and the vendor device
tree whose identity (`"google,GS201 Cheetah"` / `"Cheetah"`) ABL fixes up
and `ARM64_FDT_HANDOFF` replaces with the built-in `gs201-cheetah.dtb`.

The initial port enables the 60/120 Hz S6E3HC4 display with ambient mode and
`/dev/fp_illumination`, Mali-G710 (Panthor), Synaptics S3908 touch, Wi-Fi and
Bluetooth (BCM4389), AoC audio (`google,gs101-sound`, CS35L41 protection DSP,
PDM mics), AoC USF sensors via `steinerd`, CS40L26A haptics, max77759/max17042
charging and bypass charging, and Trusty (`g7.app` Goodix G7 optical UDFPS +
Gatekeeper + Keymaster).

Use boot/build-boot.sh with the matching Cheetah release. Provide stock
boot.img and vendor_kernel_boot.dtb under $PHONEWAVE_VAULT/cheetah/stock,
the firmware tree under firmware/tail (including trusty/g7.app), and
cheetah_dvt.reg and append/motion_state.reg under sensors. Supply the
firmware/SHA256SUMS and sensors.SHA256SUMS manifests for those trees.
Keep proprietary files private. The tested installation needs a Mesa
build with the G710 GPU ID enabled. Stock Mesa alone failed GBM init.

## Mobile service

The S5300 boots over PCIe through linux-perpetua's Shannon driver.
The bootloader supplies the board and device identity through the kernel's
device-tree handoff. The boot tail links the modem image and carrier files
to the booted slot's modem partition. EFS and modem_userdata use read-only
F2FS mounts with recovery disabled. Trusty's persist mount supplies cpsha.
Keep these device-specific files on the phone.

The tail selects dmail. Its modem-setup requests a devlink reload on the
platform control device when the SIT port is absent. The driver creates
wwan0sit0 and wwan0rfs0. The latter activates Phonewave's rfsd, which keeps
writes in /var/lib/rfsd. On S5300, set NR mode 0 after radio power-up and
read it back before continuing registration.
