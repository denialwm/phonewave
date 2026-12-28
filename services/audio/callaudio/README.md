# callaudio

Puts the sound card on its voice call profile while the modem has a call,
and back on the profile it had afterwards. Holds the call volume and the
microphone mute.

The modem and the DSP carry the speech; the host only starts the DSP's
voice graphs and routes the hardware. A card that can do that has a
`Voice Call` UCM verb: its devices sit on the kernel's policy PCM, and
enabling its microphone device asks the kernel to start the call graphs.
callaudio follows dmail's `org.dmail.Voice1.Calls` on the system bus and,
while any call is dialling, ringing on the other side, active or held,
switches the card's PipeWire device to that verb's profile, without making it
WirePlumber's stored choice. A call still ringing here keeps the normal
profile, so the ringtone plays. When the last call ends, or dmail goes away,
callaudio switches back, and on SIGTERM too.

Volume and mute are the controls the verb names as `PlaybackVolume` and
`CaptureSwitch`. The audio server never sees call speech, so it cannot apply
them itself.

The verb may name a `CallPCM`: a PCM that moves no data, whose call runs
while it is prepared in both directions, as the Qualcomm QDSP6 voice front
ends' (`VoiceMMode1`). callaudio opens it for playback and capture, prepares
both and never starts them, from the switch to the voice profile until it
switches back. Its devices then name the card's ordinary PCMs, so a ringtone
or a sound still plays during the call.

A device may name a `HoldCapturePCM`: a capture PCM that moves no data to
the host but has to run while the call is on that device. callaudio starts
it, never reads it, and closes it when the call leaves the device. Only the
`Speaker` device's is used. On the Pixel 6 it brings the speaker
amplifiers' feedback to the echo canceller.

## Build and install

Requires Rust 1.88+, libpipewire 0.3 and alsa-lib development files.

```sh
make
make check
sudo make install
systemctl --user enable --now callaudio
```

The phones get it from the `callaudio` recipe (`image/recipes/callaudio`),
which every image installs and turns on. callaudio runs in the user's
session, beside PipeWire; the user needs access to dmail (group `dmail`) and
to the sound card (group `audio`). Until a card with a `Voice Call` verb is
up, callaudio waits for one and takes no bus name: the session can start
before the audio DSP has brought the card up.

## API

Session bus, name `org.callaudio`, object `/org/callaudio`, interface
`org.callaudio.CallAudio1`. Changes go out as PropertiesChanged.

| Property | Type | |
|---|---|---|
| `Active` | `b` | the card is on its voice call profile |
| `Volume` | `u`, read-write | 0 to `VolumeMax`, highest is loudest; persisted in `$XDG_STATE_HOME/callaudio/volume` and restored across calls, speaker toggles and restarts |
| `VolumeMax` | `u` | |
| `Muted` | `b`, read-write | the other side hears nothing; only during a call, and each call starts unmuted |
| `Speaker` | `b`, read-write | the call plays on the loudspeaker: the best `Voice Call` profile with the UCM device `Speaker`, else the verb's best (the earpiece); only during a call, and each call starts on the earpiece; `NotSupported` on a card with no such profile |

```sh
busctl --user set-property org.callaudio /org/callaudio org.callaudio.CallAudio1 Muted b true
```

## License

MIT
