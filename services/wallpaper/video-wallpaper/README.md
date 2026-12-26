# video-wallpaper

Plays a video, looped, as the wallpaper of a Denial desktop or phone: on a
phone, on the home screen and on the lock screen. The hardware decoder writes
each frame into a DMA-BUF that goes to Denial as it is, through
`zwp_linux_dmabuf_v1`, on a `wlr-layer-shell` background surface cropped to
the screen with `wp_viewporter`.

| Decoder | Where | Through |
|---|---|---|
| V4L2, such as Qualcomm Iris | phones | the kernel, directly |
| VA-API | x86_64 PCs, on the graphics card Denial draws with | FFmpeg's libavcodec |

V4L2 is taken where a decoder for the video exists. There is no decoding on
the CPU.

Frames go out only when Denial asks for one, and Denial asks only while some
screen shows the wallpaper. Under an opaque app, or with the screen off, the
decoder fills its spare buffers and stops; the video goes on from the same
frame when the wallpaper shows again.

Where the video shows is Denial's to decide, by its setting
`appearance.liveWallpaperOn`: `both`, `home` or `lock`. Where it does not
show, the still wallpaper does. The always-on display is Denial's too and
never shows the video: with `lockScreen.alwaysOnContent` it is the still
wallpaper, the clock, or an app.

A video filmed upright on a phone is stored lying on its side, with a note
of how to turn it. The frames go out as they are stored and the surface's
buffer transform says how they stand, so they are turned as they are drawn
and never copied. Denial shows a turned video by drawing it on the GPU: a
display plane only crops and scales, so it takes none that needs turning.

## Use

Denial's Settings does this where the package is installed. By hand, write
the video's path to `~/.config/denial/video-wallpaper.conf`:

```
video = "/home/user/Videos/wallpaper.mp4"
```

What lies between the quotes is the path as it is: blanks, `#`, `=`, quotes
and any script are part of it, and nothing is an escape. Only a path with a
line break in it cannot be written.

On a machine with more than one screen, name the connector to play on; without
it Denial picks the screen:

```
output = DP-4
```

When that screen goes away the wallpaper waits for it to come back. Then start
it, or log in again:

```sh
systemctl --user start video-wallpaper
```

The user unit starts with the graphical session when that file exists, and a
restart of it takes up another video. `video-wallpaper stop` goes back to the
still wallpaper: it removes the file, keeping any lines beside the video's in
`video-wallpaper.conf.off` for the next one, and stops the unit.
`video-wallpaper FILE [OUTPUT]` plays a file without the configuration.

A video that was deleted ends the unit without an error, and one that does
not play here (exit code 65) fails it once; neither starts again by itself.
Any other failure is tried again, ever more rarely.

## Before a video is the wallpaper

```sh
video-wallpaper check FILE
video-wallpaper still FILE OUT.png [LONGEST]
```

`check` tells whether this device plays the video, from the file and from
what the decoder says of itself, without decoding. `still` decodes the first
frame, with the decoder the player takes, and writes it upright, at most
LONGEST pixels long, to a new file that then replaces `OUT.png`; its folder
must exist. It refuses what `check` refuses. Both print one line on standard
output and exit with 0, the size being the upright one:

```json
{"codec":"hevc","width":1080,"height":1920,"fps":29.97,"seconds":12.35}
```

or print one sentence for the person on standard error, in English or in
Chinese by the locale (`LC_ALL`, `LC_MESSAGES`, `LANG`), and exit with 1.
Wrong arguments exit with 2. On a terminal, `still` says before the sentence
what failed underneath. Neither takes longer than 12 seconds, and `still`
opens a decoder session of its own beside the player's.

On a phone each opens the decoder, which wakes the video hardware, and `still`
says all that `check` says: to set a video, `still` alone is enough.

## Videos

An MP4 or QuickTime file (`.mp4`, `.m4v`, `.mov`) with 8-bit 4:2:0 H.264 or
HEVC, which the decoder must take. It plays at the track's mean frame rate,
covering the screen and cropped at the long side, without sound.

- Of several video tracks the first that plays is taken, one that is switched
  on before one that is not.
- An edit list is followed: a video trimmed without being encoded again shows
  only the part that was kept. When that part does not start at a key frame,
  every loop first decodes the pictures before it.
- Colors follow the matrix and range the stream names, else the file. Without
  either they are BT.709 from HD up, else BT.601, narrow range, as Denial
  assumes. The player names them to the compositor, through
  `wp_color_representation_v1`, only where they differ from that.
- 10-bit video, as phones film HDR in, is refused, and so are fragmented
  files, as streams are saved in, and a stream that changes its format.

## Build and install

```sh
make
make check
sudo make install
```

On x86_64 the build needs FFmpeg 9 and libva with their headers, and libclang.

For a phone, `image/pack video-wallpaper` builds the package and
`tools/phone-install HOST video-wallpaper` installs it.
