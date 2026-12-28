# Reminders

Open work, kept until it is done. A reminder says where it was seen; it is
not part of any device's configuration.

- **Always-on brightness ranges wait for the next Denial release.** Denial
  0.7.12 rejects an `ambient-display.json` with a field it does not know, so
  the always-on display would stop working; Denial `dev` 719c8827 reads
  `brightness_range`. The Xiaomi 17's is out for its first published boot
  image: put `"brightness_range": [15, 412]` back in
  `devices/pudding/boot/tail/denial/ambient-display.json` once that release
  is out. The 12R's still has it: no new boot image for the 12R before then.
- **After a sleep, the power controller sometimes does not answer.** The
  first bandwidth request fails after 10 s (`rpmh_write_batch`, `Error
  sending AMC RPMH requests (-110)`) and what waits on it hangs. Edge 70 on
  2026-12-25 (devices-628, screen stayed black until a restart); OnePlus 12R
  on 2026-12-28 (devices-652, camera start 68 s after a sleep: cameras and
  new logins hung for some minutes, then it cleared by itself). Cause
  unknown.
- **Publish the 11T Pro's encryption.** Encrypted on the 11T Pro (vili) on
  2026-12-25. Its owners need, together: Phonewave pushed
  (`phonewave-keymint` with the QSEECOM backend, `fingerprint-phonewave`
  whose secure storage answers TrustZone's clock), and a boot image with
  the new tail (`keymint=qcom-qseecom`) on a kernel that has the SM8350 ICE
  node and the ath11k wake on Wi-Fi fix (perpetua/v7.4, 646 or later).
- **Publish the RedMagic's TrustZone disk key.** Encrypted on the RedMagic
  11 Pro on 2026-12-21 with the OneKeyMint backend (bb2d08e, d6dfb3c, not
  pushed). Push Phonewave so `phone-packages.yml` publishes
  `phonewave-keymint` with it; then build, test and publish a new phone
  image (`image/build --droidloom --published`, `image/publish`), since
  `denial-mobile-2026.12.20` carries the old package and a fresh RedMagic
  install would offer only the PIN-alone seal. No new boot image: the
  published boot-578 tail already says `keymint=qcom`.
  The Pad 4's published boot-579 says `keymint=qcom` too (2026-12-21), so
  the same push gives Pad 4 owners the TrustZone disk key; until then their
  tablet has the hardware Gatekeeper without the OneKeyMint disk socket.
- **A cable plugged in during s2idle gives no USB connection.** Seen on
  2026-12-21 on the Tab Pro (tb373fu): plugged in while asleep, the
  computer saw no USB device at all, not even after waking and unlocking
  it; the user thinks other phones do the same. Check whether the gadget
  comes back on wake on each phone (the device controller's resume and
  its VBUS or Type-C attach event while suspended), and fix it in the
  kernel or in the USB gadget service, for every phone.
- **Iris suspend crash on the RedMagic 11 Pro.** On 2026-11-30, devices-415,
  about 20 s after the video wallpaper stopped decoding, the runtime-PM
  worker's `iris_pm_suspend` → `iris_hfi_pm_suspend` →
  `iris_vpu_prepare_pc` took a synchronous external abort (a register read
  with the block's power or clock off), and the phone reset. The console log
  is in the vault, `nx809j/crashes/ramoops-iris-20261130.txt`. Find which
  register `iris_vpu_prepare_pc` reads on SM8850 and what must be on first.
- **FastRPC leaked dma-buf attachments across an ADSP restart.** On
  2026-12-12, devices-556, Denial froze on the RedMagic 11 Pro when a
  screenshot was taken: every dma-buf export and release waited on
  `dmabuf_list_mutex`, which a `cat /sys/kernel/debug/dma_buf/bufinfo` had
  died holding 60 s earlier (oops in `dma_buf_debug_show`, `dev_name()` of a
  freed device). The ADSP had restarted twice at 31 s and 65 s of that boot
  (`steinerd: sensor core lost`); FastRPC kept the context of adsprpcd's
  in-flight listener call, and its map's attachment, after the compute-cb
  device was freed. Fixed in perpetua 82dd1bfe47b8 (not pushed, in no
  release yet); until a release carries it, any ADSP restart leaves such an
  attachment, and reading `bufinfo` (`tools/phone-gpu-memory` does) can
  wedge Denial. Still open: why the ADSP restarts twice early in some boots,
  and maps an open file keeps outside a call (FASTRPC_IOCTL_MMAP, MEM_MAP),
  which are still freed only at close, after the device is gone.
- **A modeset on the lit RedMagic panel can leave it black.** On
  2026-12-10 21:14:22, devices-541, a CTM put on the lit CRTC (msm turns
  that into a full modeset to add the DSPP) logged `Turning OFF PHY while
  PLL is on`, then DSI command timeouts (-110), `retained panel did not
  wake (-110); restarting it` failing too, and `frame done timeout` /
  `failed wait_for_idle` about 12 times a second until Denial restarted
  (then `wake retained=0 ... result=0`). An earlier one, 21:08:07, warned of
  unbalanced regulator disables in `rm692h5_unprepare`. Denial 6fc90da7
  and perpetua 65f10c58d158 (devices-542) no longer modeset for a grade;
  find why a modeset of the lit rm692h5 fails while a wake from off works.
- **Shell animations stuck at 60 Hz after a Denial restart.** On
  2026-12-01 16:16, the RedMagic's first Denial restart (`systemctl restart
  denial.service`, Droidloom restarted with it) left every touch-driven shell
  animation presenting 16.6 ms apart on the 144 Hz panel: the home lagged.
  Periodic animations kept their usual pace. The next two restarts, one of
  them with the same build, ran at 6.9 ms. Nothing in the log at the time;
  `shell animation start ... presented=` in deniald's journal shows it.
- **RedMagic backlight restore fails at boot.** On 2026-12-01,
  devices-440: `systemd-backlight@backlight:9ac0000.dsi.0` fails at every
  boot with EINVAL, while the screen still shows the bootloader's splash. The
  rm692h5 panel's `update_status` sends the DCS brightness command while
  msm's DSI host is not powered yet, and `dsi_host_transfer` returns EINVAL
  (`!msm_host->power_on`); the same happens with the screen off. The system
  is then degraded, and `slot-success` will not mark a slot after a switch
  (each unmarked reboot spends a boot try). Keep the value while the panel
  is not enabled and apply it at enable.
- **USB charging current.** On the Motorola Edge 70 the ADSP starts a
  computer's USB port (SDP) at 100 mA, less than the phone draws. A udev rule
  used to raise it to the 500 mA USB 2.0 allows. Fix it in the kernel's
  battery manager driver.
- **Sleep.** Suspend is off on every phone (`70-phone-sleep.conf` in
  phonewave-system) unless the kernel's boot tail turns it on
  (`devices/<codename>/boot/tail/systemd/sleep.conf.d/70-phone-sleep.conf`).
  aston, nx809j, roadstr and tb373fu have it. Add the file to another phone's
  tail once its FEATURES Suspend row says works; the kernel chooses the
  state (`mem_sleep_default`), not a device file.
- **Wi-Fi power saving and scan addresses.** The Edge 70 had two
  NetworkManager settings: power saving on (`wifi.powersave=3`) and random
  scan addresses off (`wifi.scan-rand-mac-address=no`). Power saving lowered
  screen-on power by about 0.4 W (0.82 W against 1.23 W); a packet after an
  idle period waited up to about 0.7 s for the next DTIM. Find out whether
  ath11k still needs either, and set what it needs for every phone.
- **OnePlus 12R (aston) onto the shared image.** Before the move, its
  root was saved in the vault, `aston/backups/aston-before-image-20261105/`:
  `system-owners.tar.zst` (/etc, /usr/local, /srv, the service state under
  /var/lib and every file no package owns, owners intact), `files/` (the same
  plus /home, /root and /opt, owners lost), `droidloom-20261105-113151.tar.zst`
  (Android's storage, for `droidloomctl restore`), the package and unit
  lists, and `system.txt` (partition hashes and command line). What
  `devices/aston/rootfs/` and the old root held, and where it goes:
  - Into the boot image's tail: the GPU, Wi-Fi and Bluetooth firmware and
    the voice profile (vault `aston/firmware/tail/`); the stock firmware
    on modem_b (`stock-firmware.conf`, Qualcomm build
    Kailua.LA.1.0.r1-02022-STD.PROD-1; the OnePlus release name is still to
    find); `dmail/device.toml`; the braun calibrations (`braun/`, in
    Phonewave since 2026-11-06, not yet in a built boot image). The modem
    runs from the shared `modem-setup`, rmtfs and tqftpserv; the old EFS
    copy in the backup's /var/lib/aston-modem is no longer used.
  - The kernel loads the modules the old nyx-mainline-battery, -thermal and
    -wifi units loaded by hand (bq27xxx, adc5-gen3, iio_hwmon, icc-osm-l3,
    the WCN7850 chain) from the device tree: each has a node and a match
    table. The units are gone; the battery, temperatures and Wi-Fi are to
    check on the phone once it is reachable again.
  - Already in the image: denial.service, the settings polkit rule, the USB
    network, the real-time clamp sysctl, the haptics rule (hapticd's own
    rule takes any built-in force-feedback input), the Settings app,
    coredump storage off, resolved unicast only, msm GPU eviction off, the
    GPU floor and Wi-Fi power-save rules, radio-addr for Wi-Fi and
    Bluetooth, the dmail group, the always-on display switch rule; the
    tail carries `ambient-display.json`.
  - Shared since 2026-11-06: the astonsnd UCM profile (alsa-ucm-phonewave)
    and the image's WirePlumber rule.
  - Retired: `asound.conf` and the AGM plugins it loaded from
    /opt/nyx-audioreach (in `files/opt`), since calls run on the UCM
    "Voice Call" verb and callaudio, which every image turns on; the
    libcamera package and its sensor patches, since braun replaced libcamera
    and the tail's `braun/` carries the stock colour tuning. The old
    enrollments in
    /var/lib/aston-fingerprint are in the backup; the fingerprint stack
    itself is the fingerprint-phonewave recipe and the boot image's tail now.
  - Packages the old root had that the image lacks, such as noto-fonts-cjk,
    firefox, chromium and fprintd: `pacman-explicit.txt`.
  - Retired with the move: `devices/aston/tools/`, `rootfs/`,
    `boot/package_kernel.py`, `boot/firstboot/`, callaudio's
    `build-aston.sh` and the old denial-session.target.
- **12R (aston) ambient light.** The sensor core offers no standard
  `ambient_light`: the front tcs3720 reports OnePlus's `wise_rgb` (colour
  temperature and channel counts) and the rear stk37600
  `ambient_light_rear`. Stock Android turns them into lux in closed code,
  compensating for the panel's own light with the brightness the kernel's
  oplus_ssc_interact device reports. steinerd needs a lux it can trust
  before Light is on.
- **RedMagic (nx809j) onto the shared image.** Moved 2026-11-06: sda13,
  `linux` until then, is named `denial` and holds the image; Android keeps
  `userdata`. Before the move the old root was saved in the vault,
  `nx809j/backups/nx809j-before-image-20261106/` (as the 12R's, owners
  intact), and Android's storage. Installed clean 2026-11-10 from published
  packages and Android's storage restored from that day's backup (the vault's
  `backups/droidloom-20261110-LOCATION.md` says where it is).
  What `devices/nx809j/rootfs/` and the old root held, and where it goes:
  - Shared since 2026-11-06, boot image 233-shared: the ADSP, CDSP and
    modem firmware from modem_b; the modem through the shared `modem-setup`,
    rmtfs on its own EFS partitions and tqftpserv (it waits for the SIM
    PIN); the sensors through hexagonrpcd from the stock partitions; the UCM
    profile; the braun calibrations in the tail; Denial's scale from the
    panel's density; the haptics, ambient-display and lockup panic rules,
    sudo for wheel, the dmail group.
  - Shared since 2026-11-06, boot image 233-fingerprint: the Goodix
    Gatekeeper and secure-storage units, in fingerprint-phonewave, turned on
    from the tail; the `gatekeeper` group. Canonical secure storage is on
    again, from its /etc drop-ins (services/fingerprint).
  - Retired with the move: `boot/package.py`, `boot/initramfs/`,
    `nx809j-denial.service`, `nx809j-usb` and its networkd profile,
    `outputs.conf`, `tools/sensor-files`. The phone
    is at 10.77.71.2 over USB like every phone, so two phones on this
    workstation at once collide.
- **Pad 4 (iceland) onto the shared image.** Moved 2026-11-06, on
  `userdata` as before. The old root was too big to copy off (Android's
  storage is 108 GB), so the image was unpacked beside it on the same
  filesystem and the rescue swapped the two: the old root is on the tablet in
  `/old-root-20261106/`, with `var/tmp/old-root-explicit-packages.txt` in
  the new root listing its packages; home and Android's storage were moved
  back in place. What `devices/iceland/` and the old root held, and where it
  goes:
  - Into the boot image's tail: the GPU, touch, Wi-Fi, Bluetooth and Peri
    firmware and the audio topology (vault `iceland/firmware/tail/`); the
    ADSP firmware from modem_b (`stock-firmware.conf`), the same images the
    old root carried as `adsp-runtime.mbn`; rtc-offset turned on.
  - Into the kernel, devices-235: `rdinit=/init`, the Bluetooth driver
    options of `pad4-peri-probe.conf`, the ADSP firmware path and the
    90 °C GPU trips of `pad4-gpu-thermal`. The ADSP now starts when its
    driver probes, not after Denial as `pad4-audio-init` did; the reason
    for that order was not recorded.
  - Loaded by the kernel without help: the modules `pad4-hardware-init`,
    `pad4-display-init` and `pad4-wifi-init` loaded by hand.
  - Already in the image: zram, msm GPU eviction off, the USB network
    (10.77.71.2 instead of 192.168.77.2), Denial as the `denial` package
    instead of `/opt/denial` releases, the portal and polkit agent units.
  - Not carried over: `pad4-vm-tuning` (shmem huge pages `within_size`,
    defrag `never`), `pad4-supervooc` (its module option is gone; the kernel
    regulates SuperVOOC), the `IT` regulatory domain (see Wi-Fi country),
    `pad4-fonts.conf` and `pad4-flash`.
  - Retired with the move: `rootfs/`, `tools/` (deploy, audit, health,
    rescue, Denial release and recording tools), `boot/package_pad4_devices.py`
    and the USB rescue it packed into init_boot.
- **Fingerprint on the 12R: what is left.** Seen 2026-11-05: the helper
  runs the worker once per request. The worker's resident mode
  (`uff-resident.h`, socket in `/run/phonewave-fingerprint`) has no unit.
- **Fingerprint enrollment on the RedMagic.** Its Gatekeeper keeps the lock
  PIN, and its reader adds a finger only with the PIN proven to it, which
  Denial's root session (`sudo deniald --fingerprint-settings`) does. Once
  its own fingerprint helper asks Gatekeeper itself, Settings drops the sudo
  path and Denial the root session.
- **Wi-Fi country.** Settings sets it since 2026-11-06 (denial-apps
  `settings`: Date and time, Country or region), into wireless-regdb's
  `/etc/conf.d/wireless-regdom`; a time zone picked while none is set brings
  its country. A phone where nobody picked one stays on the world profile
  (`iw reg get`: country 00). ath11k and ath12k chips keep their own rules
  and take the user's country only with ATH_REG_DYNAMIC_USER_REG_HINTS, on
  in the mobile kernel fragment since 2026-11-06 (devices-236 on the Pad 4,
  which then reported IT). Other phones get the option with their next
  kernel build. Still open: phones with a modem could take the country from
  the network code.
- **Pad 4 Wi-Fi on one MAC.** With DBS the WCN7860 firmware splits each
  scan between its two MACs and gives the 2.4 GHz one 5180–5320 MHz, where
  on the Pad 4 it hears nothing (seen 2026-11-06 with ath12k MGMT debug: no
  frames on those channels; 5500 MHz and up came in). Networks there were
  in no scan, so the Pad 4 never joined its 5180 MHz network. Since
  devices-243 the Pad 4's Wi-Fi node has `qcom,no-dbs` and the chip runs on
  one MAC; it joins at boot. Clearing only the concurrent scan bits kept the
  split. Why that MAC hears nothing is unknown: stock Android leaves DBS on
  with the same firmware, through its own board file (`bdwlan.elf`) where
  ours is a board.bin matching no stock file, though the stock `bdwlan.elf`
  alone changed nothing. Pudding and the RedMagic have the same chip; whether
  their scans miss those channels is unchecked.
- **Pad 4 home screen: native app icons do nothing.** Seen 2026-11-06 on
  Denial 0.6.2: tapping or holding Calls, Camera, Messages, Sensors or
  Settings on the home grid does nothing, while Droidloom icons work and the
  same apps open from the desktop launcher. No launch request reached
  deniald. The home layout came from the old root (`~/.config/denia-home/
  layout.json`), the native apps last at slots 59–63. Cause unknown.
- **Pad 4 taskbar is a hand-built shell.** Denial 0.6.2's packaged shell
  has no taskbar and phones get no plugin manager, so the tablet runs the
  0.6.2 shell with `denial_taskbar` in place of the top bar, compiled here
  against the same ARM64 engine and activated with `denialctl ui activate`
  (`~/.local/share/denial/plugin-candidates/iceland-taskbar-0.6.2/bundle`).
  The next Denial release rejects it (source mismatch) and falls back to the
  packaged shell: phones need a way to compose plugins.
- **First-start setup: what is left.** Built 2026-11-06: Denial `dev`
  010c10e (setup in the shell), Phonewave `first-user`, the `denial-setup`
  account and its polkit rule. First real run 2026-11-07 on the Moto, an
  image built with `--dev-access --setup` and Denial from `tools/build`
  (0.2.1.r341.g010c10ef): the user went through setup ("it worked, quite
  nice for a first try"); the account, the device's name, time zone and the
  Wi-Fi joined in setup were all there after. Second run 2026-11-10 on the RedMagic, an
  image of published packages only (`image/build --published`, Denial
  0.6.3, Droidloom release 32, Google apps flashed with it): setup made
  the account and Droidloom was handed to it.
  Third run the same day, the same image without `--dev-access`: the user
  set it up and it works.
  Still open:
  - the Pad 4 keeps `denial-setup`, its home and the test shell in
    `/var/lib/denial-setup`; nothing runs as it.
- **USB gadget after an external monitor on the RedMagic.** After a
  monitor has been connected over USB-C, USB does not work until the phone
  reboots; unplugging and replugging the cable alone is fine (user,
  2026-11-09). Seen 2026-11-07: binding the gadget again failed,
  `cdc_ethernet bind returned -19` and `failed to start phone: -19`; the
  computer saw no device until the phone rebooted, which bound it at once.
- **Internet over USB on this workstation.** The phone resolves names over
  the cable alone (systemd-resolved's fallback servers), and the computer's
  USB connection is NetworkManager's "shared", but the workstation's
  `/etc/nftables.conf` drops every forwarded packet, so nothing past it
  answers. Seen on the Edge 70, 2026-11-05.
- **Google apps package.** Published by hand since 2026-11-10 at
  `packages.denialwm.org/gapps/aarch64/`, outside Droidloom's repository and
  every image: users flash it in the rescue (`fastboot flash package`). It
  is built here from the LiteGapps add-on in `droidloom/.work/gapps-arm64`
  (`tools/build` packs it with each Droidloom build) and uploaded with its
  `.sha256` to `/srv/packages/gapps/aarch64/` on the package server. One
  package serves every Droidloom release until the Android base images move;
  a new base needs a new package there. No x86_64 package is published.
  Not checked yet (seen 2026-11-12): whether the published file was built
  for the published Droidloom's base. Several different files carry the
  same name and version, and Droidloom stops at start on a mismatch ("GApps
  image identity mismatch"): compare the `base_images` in its
  `usr/lib/droidloom/addons/gapps/manifest.json` with the published
  droidloom-image's `usr/lib/droidloom/images/images/*.img`.
- **Droidloom release name on package installs.** A restore on the packaged
  release 30 said the phone runs release "unknown": the backup's release check
  cannot read a package install's release.
- **Audio command timeout at boot on the RedMagic.** Seen 2026-11-10 on
  devices-321, on every boot checked: six seconds after the ADSP comes up
  the kernel logs `qcom-apm gprsvc:service:2:3: CMD timeout for [1001021]
  opcode`. The sound card appears all the same. Cause unknown.
- **Display commit timeouts on the Pad 4.** Seen 2026-11-29 on devices-408
  (up 3 days), none before that day: under a heavy game (Endfield in
  Droidloom) the kernel logs `dpu_encoder_phys_vid_wait_for_commit_done`
  `vblank timeout` and `wait for commit done returned -110`, twice 50 ms
  apart (one per DSI encoder), every 8 to 14 s; 282 in the worst hour. One
  burst came beside a GMU `delay in fenced register write`. None during video
  playback or on the desktop. Each one stalls that commit; cause unknown,
  likely the display's bandwidth vote while the GPU is busy.
