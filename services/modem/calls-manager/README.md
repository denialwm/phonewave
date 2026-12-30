# calls-manager

Handles the modem's calls for whichever calls app the user set, as Android's
telephony does for the dialer. It follows dmail's `org.dmail.Voice1.Calls`:

- While a call rings it loops the ringtone through PipeWire / PulseAudio
  (`libpulse.so.0`) at Denial's `sound.ringVolume` (0 to 1, default 0.8),
  following live changes while ringing and restoring media volume and any
  muted streams as soon as ringing stops. A call waiting behind another does
  not ring or vibrate.
- The ringtone is Denial's `sound.ringtone`: empty for the default, `none`
  for silence, `denial:NAME` for another of Denial's own tones, or the path of
  a WAV, FLAC, Ogg, Opus or MP3 file. Denial's own are code, built in from
  [denial-sounds](../../audio/sounds).
  [tone-decoder](../../audio/tone-decoder) decodes a file while it plays. One
  that is missing, damaged or not ready within 0.3 seconds leaves the call to
  the default tone: a call always rings.
- In silent mode (`sound.silent`) a call vibrates and does not ring.
- Unless `sound.vibrateForCalls` is false and silent mode off, it asks
  [hapticd](../../haptics/hapticd) for Android's default ring pattern, 1 s on
  and 1 s off, until the call is answered, turned down or missed. A silent
  ringtone vibrates too.
- It posts the call as a notification of the calls app set in Denial
  (`lockScreen.callsApp`, by default denial-apps' Calls): a banner with
  Decline and Answer while it rings, then a quiet one with Hang up. The
  caller's name comes from the user's contacts (vCard files in
  `$XDG_DATA_HOME/contacts`), else from the SIM's, through dmail. Answer opens the calls app.
- While the phone is locked, a ringing call starts the calls app. Denial
  shows that app's window over the lock screen while its call notification
  stands.

The calls app itself talks to dmail for everything else: dialling, the call
screen, the call log. Call audio is [callaudio](../../audio/callaudio)'s.

## Build and install

Requires Rust 1.88+.

```sh
make
make check
sudo make install
systemctl --user enable --now calls-manager
```

The phones get it from the `calls-manager` recipe
(`image/recipes/calls-manager`), which every image installs and turns on. It
runs in the user's graphical session; the user needs access to dmail (group
`dmail`).

## License

MIT
