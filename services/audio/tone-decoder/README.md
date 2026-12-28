# tone-decoder

A library for what rings with a file the person chose:
[calls-manager](../../modem/calls-manager) and denial-apps' clock service. It
decodes WAV, FLAC, Ogg (Vorbis and Opus) and MP3 on a thread of its own and
loops them from memory:

- `Tone::open(path)` returns at once, `ready(deadline)` waits a bounded time
  for the first quarter of a second, and the rest is decoded while it plays.
  A file that is missing, damaged, not a regular file or too slow is an error
  there, before anything sounds, so the caller rings with its own tone.
- It keeps the first minute, at most 11 MiB, which fades out at the cut, and
  reads no more than 64 MiB of a file. Loops under 1.5 seconds are spaced out
  to 2.
- Samples come out as 16 bit stereo at the file's own rate.

Vorbis, FLAC, MP3 and WAV are decoded by
[symphonia](https://github.com/pdeljanov/Symphonia) (MPL-2.0). Opus goes
through `libopus.so.0`, which PipeWire depends on; it is loaded when an Opus
file is opened, so nothing links against it.

`make check` formats, lints and tests it. Whoever uses it names it by path;
their package's version does not follow this folder's commits.
