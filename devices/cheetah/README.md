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

## Camera data for a private install

For a release with CONFIG_VIDEO_GS201_CSIS enabled, build-boot.sh runs
boot/camera-data before packing the read-only boot tail. It generates the
four sensor tables and the DC-PHY table in firmware/google/gs201-camera/.
Keep the input, generated files and resulting boot image private.

On the build host, install Python 3 with venv, curl, unzip and debugfs
(e2fsprogs, often in /usr/sbin). In a fresh private directory, prepare
the pinned omamobile extractor and its dependencies:

```sh
set -e
base=https://raw.githubusercontent.com/omamobile/omamobile/f3aeb4b79a40a16c2b2f149f56b83c21af7ddb7c/tools
curl -fsSLO "$base/extract-camera-data"
curl -fsSLO "$base/camera-requirements.txt"
sha256sum -c <<'SUMS'
5ad83a6a202ca821f0577e33e39bb7b4217900add78c70fcc1f897bee936e427  extract-camera-data
fc9fe2200474dc5414008f2abc324ad5d81680356697d2203dfc3a5e5fbeacae  camera-requirements.txt
SUMS
python3 -m venv env
. env/bin/activate
python3 -m pip install --require-hashes -r camera-requirements.txt
export PATH="$PATH:/usr/sbin"
export PHONEWAVE_CAMERA_EXTRACTOR="$PWD/extract-camera-data"
```

For an already running Cheetah, set PHONEWAVE_CAMERA_HOST to a trusted
SSH destination with root access (for example, export
PHONEWAVE_CAMERA_HOST=root@cheetah). The helper runs Phonewave's stock
partition parser over SSH, mounts the current slot's single-extent vendor
partition read-only in a private mount namespace and copies only the camera
APEX to temporary host storage. This needs bash and util-linux on the phone.
For first install or another partition layout, instead export
PHONEWAVE_CAMERA_APEX with the absolute path to the same phone's
vendor/apex/com.google.pixel.camera.hal.apex from its stock image.

Run boot/build-boot.sh as above with these variables exported. Allow space
for the APEX and its unpacked contents in TMPDIR. Extraction runs only
on the build host. No extractor or SSH connection is needed at boot.

The same APEX supplies the main camera's golden lens-shading grid. The
builder normalizes each channel at the optical center, averages both
green planes and samples every second node for Braun's 17 by 13 grid.
This single map corrects brightness falloff at all color temperatures.
It does not provide a white-balance locus or color correction matrix.
If the optional grid is absent or unsupported, the lens roles and focus
settings still apply. Keep the generated profile private with the tail.
