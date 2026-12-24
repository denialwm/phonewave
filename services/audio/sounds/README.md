# denial-sounds

Denial's own tones: ringtones, notification sounds and alarms. They are Rust
code, not sound files: a small synthesizer makes a tone from sines when it is
played, a notification sound in 8 to 50 ms on a Snapdragon 8 Elite Gen 5 and a
ringtone in a quarter of a second at most.

| Kind | Tones, the default first |
|---|---|
| `ringtones` | Denial, Arcade, Aurora, Carousel, Comet, Harbor, Lantern, Meadow, Night Train, Telephone, Tide |
| `notifications` | Message, Notification, Bloom, Bubble, Chirp, Drop, Glass, Hum, Knock, Pebble, Ping, Ripple, Spark, Token |
| `alarms` | Dawn, Bells, Chime, Classic, Horizon, Pulse |

In Denial's settings one of them is `denial:` and its name, such as
`denial:Tide`. A name belongs to one tone, whatever its kind. `Denial`,
`Message`, `Notification` and `Dawn` are the defaults and keep their names.

## Who plays them

As a library, `denial_sounds::make(name)` returns the samples, 48 kHz, 16 bit
stereo. What must always ring has them built in:
[calls-manager](../../modem/calls-manager) for calls and denial-apps'
denial-clockd for alarms. Their packages' versions do not follow this folder's
commits.

As a program, for deniald's notifications and for Settings:

```sh
denial-sounds list notifications
denial-sounds play Spark --volume=0.2
```

`play` hands the samples to `pw-play`, with the options after the name, and
becomes it, so ending the process ends the sound.

A person's own tones are files in `ringtones/`, `notifications/` and `alarms/`
under `$XDG_DATA_HOME/sounds/denial/`; this program does not read them.

## Adding one

Write a function in `src/ringtones.rs`, `src/notifications.rs` or
`src/alarms.rs` with the instruments of `src/synth.rs` and add it to its list
in `src/lib.rs`. An alarm also needs its variant in denial-apps'
`libraries/denial-clock/src/model.rs`, whose tests say when one is missing.

- Ringtones and alarms are loops: notes, echoes and room that run past the end
  go on at the start, so the seam is not heard.
- The ringtones are equally loud, the notification sounds too, and no peak is
  cut (`src/loudness.rs`, ITU-R BS.1770).

`make check` formats, lints and measures every tone (length, peak, loudness,
balance, offset, seam, end). To see the numbers:
`cargo test --release -- --nocapture --test-threads=1`.
