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
stereo, and `denial_sounds::player` plays them. What must always ring has the
tones built in:
[calls-manager](../../modem/calls-manager) for calls and denial-apps'
denial-clockd for alarms. Their packages' versions do not follow this folder's
commits.

As a program, for deniald's notifications, denial-clockd's alarms and Settings:

```sh
denial-sounds list notifications
denial-sounds play notification Spark
denial-sounds play ringtone "$HOME/Music/Song.ogg"
denial-sounds pipe alarm 48000
```

`play` plays a tone or a file once; `pipe` plays the 16 bit stereo samples of
its standard input until that ends. End either with SIGTERM, never SIGKILL: it
puts the output back first.

## How loud

Each kind has its volume in Denial's settings, 0 to 1, followed while a sound
plays: `sound.ringVolume`, `sound.notificationVolume` and `sound.alarmVolume`.
An alarm is never below 0.15. In silent mode (`sound.silent`) only alarms
sound. The volume is what is heard, whatever the media volume is: a sound
louder than the output lets through has louder samples, in floating point, and
the output turns them down to what they should be. The output stays as it is,
and music goes on at its own volume under a notification. A call and an alarm
mute the rest.

An output at 0 or muted lets nothing through. It is put at 1% meanwhile, where
the rest is at -120 dB, and back at the end. It was raised to 100% until
2026-12-28: a call that took the output away as it was being put back gave it
back at 100%, and the next thing to play was as loud as the phone can be.
**Never raise an output further than that.**

Headphones over Bluetooth that apply the volume themselves cannot be used this
way: a call or an alarm raises them as far as its own volume, a notification is
at most as loud as the media volume.

A stream stays on the output it began on, since samples meant for one output
could be far too loud on another; the player makes a new one when headphones
come or go. What records the output before its volume (`pw-record` of a
monitor) has a sound's samples as loud as they were made.

Programs do this together through `$XDG_RUNTIME_DIR/denial-sounds/`, so a call
that comes during an alarm does not take the raised output for the media
volume. `src/shared.rs` says what is there. While a sound is louder than the
output, the media volume is what `output-NAME` says, and a program that changes the media
volume changes it there, as deniald does.

A person's own tones are files in `ringtones/`, `notifications/` and `alarms/`
under `$XDG_DATA_HOME/sounds/denial/`; `list` does not name them.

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
