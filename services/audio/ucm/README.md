# ucm

The ALSA UCM profiles of the phones' sound cards, laid out as
`/usr/share/alsa/ucm2`, in one package beside Arch's `alsa-ucm-conf`:
`alsa-ucm-phonewave` (`image/recipes/alsa-ucm-phonewave`). ALSA picks a
profile by the card's driver and name, so every phone gets them all and uses
its own.

| Card | Phone |
|---|---|
| `eliza/Motorola-Edge70` | Motorola Edge 70 |
| `sm4250/Motorola-Moto-G42` | Motorola Moto G42 |
| `sm7250/barbet` | Google Pixel 5a |
| `gs101/Pixel 6` | Google Pixel 6 |
| `sm8550/astonsnd` | OnePlus 12R |
| `sm8450/Nothing-Phone-2` | Nothing Phone (2) |
| `sm8250/Xiaomi 11T Pro` | Xiaomi 11T Pro |
| `kaanapali/Nubia-NX809J` | RedMagic 11 Pro |
| `kaanapali/OnePlus-Pad4` | OnePlus Pad 4 |
| `kaanapali/Xiaomi-17` | Xiaomi 17 |
| `sm8750/OnePlus-Pad3` | OnePlus Pad 3 |
| `mt6877_mt6359/oneplus-ivan` | OnePlus Nord CE 2 5G |
| `mt6897_mt6368/tb373fu-audio` | Lenovo Idea Tab Pro |

WirePlumber sets the phones' cards to software volume, except the Pixel 6's
(its call volume is the AoC's)
(`image/rootfs/usr/share/wireplumber/wireplumber.conf.d/51-phone-audio.conf`).

## Moto G42 levels

The card's amplifier gains are fixed in
`ucm2/Qualcomm/sm4250/Motorola-Moto-G42/HiFi.conf`, in each device's
EnableSequence; PipeWire's software volume sits on top. Change them there
and try them live with `amixer -c0 cset name='<control>' <value>` while
something plays; re-enabling the device applies the file's value again.

| Output | Control | Range | Set | Notes |
|---|---|---|---|---|
| Speakers | `Speaker PCM Playback Volume`, `Earpiece PCM Playback Volume` | 0-360, 0.25 dB steps, 360 = 0 dB | 300 (-15 dB) | Both AW88261 amps play music, as a stereo pair. 0 dB and -3 dB were too loud. |
| Headphones | `HPHL Volume`, `HPHR Volume` | 0-20, 20 the loudest | 8 | 20 and postmarketOS's 14 were far too loud, 10 still loud. |

Calls set their own amplifier levels in `VoiceCall.conf` (speakerphone
300, earpiece 270).

The card plays in S16LE (`51-phone-audio.conf`): in S24_32LE, which
PipeWire otherwise picks, the DSP plays everything far quieter, and these
levels would be far too low.
