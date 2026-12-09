# fsr4-npud

Hexagon NPU daemon for live FSR 4.1.1 INT8 upscaling on Qualcomm CDSP
devices (Snapdragon 8 Elite / Hexagon v81).

- Listens on abstract Unix socket `@denial-fsr4-npu` so both native aarch64
  processes and x86-64 games running under FEX / Steam pressure-vessel can
  connect without bind-mounting socket files.
- Compiles the 38-conv INT8 U-Net graph directly from the 128 KB raw
  `FSR4UPSCALER_InitializerBuffer` weights for any tensor size `(tw, th)`
  divisible by 4, and caches the finalized QNN HTP context binary on disk.
- Allocates zero-copy `/dev/dma_heap/system` dma-bufs (`tensor` int8 input,
  `head` int16 output), registers them with FastRPC + QNN HTP, and hands
  their file descriptors to the client over `SCM_RIGHTS`.
- Votes HTP burst clocks on frame execution and drops back to power saver
  after 2 seconds of idle time.

Neither Qualcomm QAIRT runtime libraries nor AMD FSR 4 weights are stored in
this repository. Build with `QAIRT_ROOT` pointing at a local QAIRT SDK
checkout for the QNN C headers.
