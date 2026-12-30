# Mesa patches

Patches for GPUs that Mesa main does not run right yet. The recipe applies
the ones `_patches` in `../PKGBUILD` lists, in that order. To change the set,
edit the list, raise `pkgrel` and run `image/pack mesa-denial`.

- `turnip-no-BV-pipe-on-the-Adreno-722.patch`: the A722 has no BV pipe, so
  Turnip keeps concurrent binning off and registers no BV bin preamble on it.
  Before, the BV amble replaced the BR one, and a render pass resumed after
  preemption ran without its CCU setup for GMEM: CCU write faults at IOVA 0x0
  to 0x1240 and corrupted tiles in GPUI apps. Main at 98a55f45 still
  glitches on the Edge 70 without it (2026-11-04).
- `turnip-linear-storage-images-and-wave64-compute-on-the-Adreno-722.patch`:
  two A722 faults that drew GPUI's compute backdrop blur as hard-edged
  rectangles. Compute stores to a tiled storage image use another bank
  swizzle than the texture unit, blitter and render backend read with
  (rows 16-31 of every 32 land 512 bytes away at a 1024-byte pitch), so
  storage images are linear on the A722. And compute workgroups that run
  as one 128-thread wave and share memory across a barrier now and then
  come out wrong whole, so compute shaders stay wave64 there unless the API
  asks; fragment shaders still double. Test without a build:
  `FD_DEV_FEATURES=supports_uav_ubwc=0` hides the first (UBWC off makes
  storage images linear) and `IR3_SHADER_DEBUG=thread64` the second
  (2026-12-15).
- `freedreno-the-A620-register-file.patch`: Mesa sizes the A620's
  register file at the A630's 96 vec4; the downstream driver counts it in
  the A650 family, at 64. At 96 a fragment shader of 33-48 registers ran as
  a 128-thread wave, and Denial's Vulkan renderer hung the Pixel 5a's GPU
  within seconds of an app window opening (denial#470). Test without a
  build: `FD_DEV_FEATURES=reg_size_vec4=64`, with fresh shader and pipeline
  caches, since neither cache key holds it (2026-12-25). The patch also
  raises the A620's fibers per SP to the A650's 128 * 2 * 16: at
  128 * 16 every spilling shader wrote past its private memory.
- `freedreno-the-A740-SP_DBG_ECO_CNTL.patch`: upstream c534b8df8331,
  in Mesa 26.3.1 but not yet in 98a55f45. With the old value even simple
  Vulkan content hangs the Adreno 740 at random (droidloom#195). Droidloom's
  Android Mesa carries the same change. Drop it when `_commit` moves past it.
- `turnip-wide-fragment-waves-and-sysmem-on-the-Adreno-610.patch`: fragment
  shaders on the A610 run at THREAD128, and the autotuner prefers sysmem.
  GPU time a frame while scrolling, at 1115 MHz on the Moto G42: Settings
  4.9 to 3.2 ms, Files 4.1 to 3.3, Packages 15.6 to 12.5, with the same
  pixels in 14 test shaders. Compute stays at THREAD64: with
  `FD_DEV_FEATURES=supports_double_threadsize=1`, which looks like the same
  change without a build, subgroup ballots miss half of the threads.
  `TU_AUTOTUNE_ALGO=bandwidth` and `IR3_SHADER_DEBUG=thread64` undo the two
  parts (2026-12-28).
- `panfrost-add-the-Mali-G78.patch`: the Pixel 6's GPU (product ID 0x9202)
  is not in panfrost's model table at 98a55f45, which has its smaller
  sibling, the G68. One entry with the G68's values.
- `panvk-add-Valhall-v9-JM-support.patch`: enables PanVK on Valhall v9 Job
  Manager GPUs (Mali-G57, G68, G77, G78) used by the Nord CE 2 (ivan) and
  Pixel 6 (oriole), pairing Valhall descriptors, ISA, and IDVS
  MALLOC_VERTEX_JOB with the panfrost JM submission backend.
- `panvk-run-on-Valhall-v11.patch`: PanVK starts on v11 without
  `PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1`, as it does on v10 and v12. The
  Idea Tab Pro's Mali-G615 (tb373fu) ran Denial on PanVK with the variable
  in a drop-in of its boot image's tail, which configured Denial for one
  phone through its environment.
- `turnip-wait-sync-after-sfu-and-loads-on-the-Adreno-620.patch`:
  A620 shaders can wedge in the SP on shared-register and texture/memory
  producers (SFU `rcp`/`rsq`/`sqrt`, uniform/shared writes, local/global
  loads, texture/image samples) unless explicit `(sy)+(ss)` follows them
  (RBBM_STATUS `00E714E5`/`00F70585`, hangcheck recovers the flutter task).
  Add a per-device property set on the A620 and run the `IR3_DBG_FULLSYNC`
  `dbg_sync_sched` pass twice in every shader stage, so each
  `is_ss_producer`/`is_sy_producer` instruction gets two `(sy)+(ss)` NOPs.
  Glass's frost-chain colour transform is a compute shader, so fragments
  alone are not enough, and one pass still faulted for non-default
  `glass.saturation`. Verified clean-cache on the Pixel 5 (redfin): Turnip
  and Impeller start with Vulkan, Settings opens with no new GPU fault, and
  the Glass colour/opacity controls keep Settings up with zero GPU faults;
  without it, startup/Settings/glass fault and deniald dies with
  `ERROR_DEVICE_LOST`.
- `turnip-disable-8bpp-ubwc-on-the-Adreno-620.patch`: A620 `has_8bpp_ubwc` is
  false: UBWC for single-plane 8-bit images (the Flutter glyph atlas) renders
  corrupted glyphs under Impeller Vulkan. `TU_DEBUG=noubwc` and
  `FD_DEV_FEATURES=has_8bpp_ubwc=0` both fix the keyboard; disabling only
  8bpp UBWC keeps UBWC for the normal output/app buffers.

## Chasing GPU faults

A devcoredump watcher keeps every fault, not just the first:

    systemd-run --unit gpu-capture sh -c 'while :; do
      for d in /sys/class/devcoredump/devcd*; do [ -e "$d/data" ] || continue
        cat "$d/data" > /var/tmp/gpu-capture/devcd-$(date +%H%M%S).txt
        echo 1 > "$d/data"; done; sleep 0.3; done'

The msm tracepoints show who preempted whom, and when, next to each submit:

    T=/sys/kernel/tracing
    echo 1 > $T/events/drm_msm_gpu/msm_gpu_preemption_trigger/enable
    echo 1 > $T/events/drm_msm_gpu/msm_gpu_submit/enable
    echo 8192 > $T/buffer_size_kb; echo 1 > $T/tracing_on

Capture an app's submits with `FD_RD_DUMP=enable FD_RD_DUMP_PATH=DIR`. Each
submit becomes one .rd file. Don't use `FD_RD_DUMP=full`: it waits on every
submit, so preemption never happens and the bug goes away.

The freedreno tools come from the same Mesa source, built with
`-Dtools=freedreno -Dfreedreno-kmds=msm -Dgallium-drivers= -Dvulkan-drivers=
-Dplatforms= -Dglx=disabled -Degl=disabled -Dgbm=disabled -Dllvm=disabled`
and `debug/replay-overlap-and-preempt.patch` applied. Plain `replay` waits on
every submit too. With the patch, two replays on different priorities preempt
each other, the way the compositor (ring 0) preempts Turnip (ring 2):

    FD_REPLAY_PRIO=2 FD_REPLAY_REPEAT=20 replay app.rd &
    FD_REPLAY_PRIO=0 FD_REPLAY_REPEAT=20 FD_REPLAY_GAP_US=500 replay other.rd

Keep repeat counts small. A GPU stuck in hangcheck recovery blocks a software
reboot, and the phone then needs a hard reboot. `crashdec` reads the saved
dumps once their revision line names the GPU.
