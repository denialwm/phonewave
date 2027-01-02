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
| `sm8550/Motorola-Edge40Pro` | Motorola Edge 40 Pro |
| `sm8450/Nothing-Phone-2` | Nothing Phone (2) |
| `sm8450/Xiaomi-Pad-6-Pro` | Xiaomi Pad 6 Pro |
| `sm8250/OnePlus8` | OnePlus 8 |
| `sm8250/Xiaomi 11T Pro` | Xiaomi 11T Pro |
| `sm8250/Xiaomi Sweet-K6A WCD9375` | Xiaomi Redmi Note 12 Pro 4G |
| `kaanapali/Nubia-NX809J` | RedMagic 11 Pro |
| `kaanapali/OnePlus-15` | OnePlus 15 |
| `kaanapali/OnePlus-Pad4` | OnePlus Pad 4 |
| `kaanapali/Xiaomi-17` | Xiaomi 17 |
| `sm8750/OnePlus-13` | OnePlus 13 |
| `sm8750/OnePlus-Pad3` | OnePlus Pad 3 |
| `mt6877_mt6359/oneplus-ivan` | OnePlus Nord CE 2 5G |
| `mt6897_mt6368/tb373fu-audio` | Lenovo Idea Tab Pro |

WirePlumber sets the phones' cards to software volume, except the Pixel 6's
(its call volume is the AoC's)
(`image/rootfs/usr/share/wireplumber/wireplumber.conf.d/51-phone-audio.conf`).

## Xiaomi Pad 6 Pro profiles

`sm8450/Xiaomi-Pad-6-Pro` has two card profiles over one `liuqin_speaker`
PCM. `HiFi` is the default and follows the stock stereo layout (all four
CS35L41 amplifiers on the stock RX pair 0/1, exposed as stereo FL/FR plus the
mic capture path). `HiFi Quad` is the optional 4.0 layout: it reprograms each
amplifier's ASPRX1/ASPRX2 slot positions (TL 0/1, TR 1/0, BL 2/3, BR 3/2)
and exposes FL/FR/RL/RR. Both share the same topology and wait for
`/run/liuqin-speakers/ready`, which `cs35l41-protection` creates after
verifying the unit's persist speaker calibration; without it the amplifiers
remain muted. Use `HiFi` for normal stereo playback and `HiFi Quad` for true
four-channel output.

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
| Bottom and top mics | `TX_DEC0 Volume` (ADC gain `ADC1 Volume` left at 12) | 0-124, 1 dB steps, 84 = 0 dB | 102 (+18 dB) | At 0 dB normal speech peaked near -30 dBFS (RMS -47); at +18 dB, -6 to -13 dBFS (RMS -27). Set back to 84 on disable. |

Calls set their own amplifier levels in `VoiceCall.conf` (speakerphone
300, earpiece 270), and keep the mic decimator at 0 dB.

The card plays in S16LE (`51-phone-audio.conf`): in S24_32LE, which
PipeWire otherwise picks, the DSP plays everything far quieter, and these
levels would be far too low.
