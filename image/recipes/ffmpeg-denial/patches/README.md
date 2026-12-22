# FFmpeg patches

The recipe applies the ones `_patches` in `../PKGBUILD` lists, in that
order. To change one, raise `pkgrel` and run `image/pack ffmpeg-denial`.

- `av_stream_get_first_dts-for-Chromium.patch`: Arch's, unchanged.
- `fix_build_with_vulkan_headers_1.4.370.patch`: Arch's upstream FFmpeg fix (`8538c6528448`), unchanged.
- `v4l2-m2m-drm-prime-av1.patch`: the V4L2 mem2mem decoders offer
  AV_PIX_FMT_DRM_PRIME beside the software format. Each capture buffer's
  planes are exported once with VIDIOC_EXPBUF and described in an
  AVDRMFrameDescriptor kept with the buffer; the frame's `buf[0]` queues the
  buffer back when released. Adds `av1_v4l2m2m` and P010 capture, and makes
  the stateful decoders behave on Iris: a 10-bit stream gets new P010
  buffers at its visible size, frames the stream does not show are not
  handed out, and timestamps survive when the caller sets no time base
  (Firefox). Made on n9.0.2 and refreshed on n9.1; on a new release,
  rebase it there and refresh the file with `git format-patch`.
- `v4l2-m2m-enc-padded-source.patch`: the V4L2 mem2mem encoders lay the
  frame out at the source format's stride and height, which the driver may
  pad (Iris aligns NV12 to 128 x 32: 3840x2160 becomes 3840x2176); before,
  the copy read past the frame (a crash at 2160 lines) and a width that is
  not a multiple of 128 sheared (1366: PSNR 8.7 dB, now 42 dB). An end of
  stream before the first frame (a muxer that fails to start, such as
  Matroska, which needs extradata these encoders never set) ends at once
  instead of waiting for a last buffer forever.
- `v4l2-m2m-dec-duration.patch`: a decoded frame has its packet's duration,
  found by the pts, as V4L2 carries none. Without it Firefox takes a frame
  for over as soon as it starts, and shows a 60 fps video at 30.
- `v4l2-m2m-dec-flush.patch`: `avcodec_flush_buffers` opens a new session;
  frames of the old one stay valid until released. Without it the decoder
  takes nothing more after the end of a stream, so a video that loops, is
  played again or is sought in stands still. Emptying the queues of the same
  session, as V4L2 has it, does not work on Iris for every codec: VP9 never
  marked its last buffer after a drain, H.264 failed when the capture queue
  waited for the source change.
- `v4l2-m2m-dec-10bit.patch`: 10-bit streams decode into P010. The decoder
  asks the driver for it when the caller's `pix_fmt` is 4:2:0 at 10 bits
  (`yuv420p10le` has no V4L2 format), and after a source change it takes the
  pixel format the driver found instead of asking again for the first one,
  so callers that set no `pix_fmt` get P010 too. Without it the Edge 70 gave
  clipped 8-bit NV12 for HEVC and AV1, and no frames for VP9; whether that
  happens depends on whether the driver has read the stream before the
  capture queue is first set up.

## Testing on a phone

Each clip's hardware decode against FFmpeg's software decode, frame by
frame:

    ffmpeg -c:v hevc_v4l2m2m -i CLIP -pix_fmt p010le -f framemd5 - | grep ^0,
    ffmpeg -i CLIP -pix_fmt p010le -f framemd5 - | grep ^0,

with `nv12` for 8-bit clips; the hash columns match. With `-stream_loop 4`
before `-i` and `-fps_mode passthrough` after it they go through flushes. Test from a container
(MP4, WebM), as players feed the decoders. In Firefox, `MOZ_LOG=FFmpegVideo:5,Dmabuf:4` shows
`V4L2 codec hevc_v4l2m2m`, `Requesting pixel format DRM PRIME` and a `V4L2
Got one frame` line per frame.
