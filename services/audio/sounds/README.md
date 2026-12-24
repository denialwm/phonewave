# denial-sounds

Denial's own tones: ringtones, notification sounds and alarms, made here
from sines. A small synthesizer writes them as 48 kHz, 16 bit stereo WAV
files on the computer that builds the package; a phone gets the files and
none of the program.

| Folder under `/usr/share/sounds/denial/` | Tones |
|---|---|
| `ringtones/` | Denial, Aurora, Carousel, Lantern, Meadow, Night Train, Telephone, Tide |
| `notifications/` | Message, Notification, Bloom, Drop, Glass, Knock, Pebble, Spark |
| `alarms/` | Dawn, Chime, Bells, Pulse, Classic, Horizon |

A tone's name is its file's name. `Denial`, `Message`, `Notification` and
`Dawn` are the defaults: they stay, under these names. A person's own tones
go in the same three folders under `$XDG_DATA_HOME/sounds/denial/`.

Who plays them: calls-manager (`services/modem/calls-manager`) the ringtone,
denial-clockd (denial-apps) the alarms, and deniald the notification sounds,
the message tone included.

- `Denial.wav` is compiled from calls-manager's `src/ringtone.rs`, the tone it
  rings with when this package is missing. The package's version follows this
  folder's commits, so a change to that tone needs one here too.
- Dawn, Chime, Bells, Pulse and Classic are Clock's built-in tones, note for
  note (denial-apps, `libraries/denial-clock/src/audio.rs`). A change goes in
  both places.
- Ringtones and alarms are loops: notes, echoes and room that run past the end
  go on at the start, so the seam is not heard.
- The other ringtones are as loud as Denial, the notification sounds are
  equally loud, and no peak is cut (`src/loudness.rs`, ITU-R BS.1770).

`make` writes the files to `target/tones`, `make check` formats, lints and
measures every tone (length, peak, loudness, balance, offset, seam, end), and
`make install DESTDIR=... PREFIX=/usr` installs them. To see the numbers:
`cargo test --release -- --nocapture --test-threads=1`.
