# cs35l41-protection

Runs a phone's Cirrus Logic CS35L41 speaker amplifiers as stock does:
Cirrus's speaker protection on each amplifier's DSP, given the phone's
factory calibration, at stock's levels. Upstream cs35l41 starts on the
ASP, past the DSP, unmuted; without protection a loud stream can damage
the speakers.

Each sound card's control device starts `cs35l41-protection@controlCN`
(`packaging/70-cs35l41-protection.rules`). It runs only on a phone whose
boot image's tail has `cs35l41-protection.conf`, and sets up only the card
the conf names. It:

1. mutes every amplifier and removes the ready file;
2. reads and checks every amplifier's factory calibration, and the levels
   against the conf's ceilings, before any firmware loads;
3. loads the protection firmware on each DSP, waits for its controls, hands
   each amplifier its calibration and reads it back;
4. routes the DSP, sets the levels, and creates the ready file, which the
   phone's UCM profile waits for before it offers the speakers;
5. restarts a WirePlumber or callaudio that read the profile before.

Any failure leaves every amplifier muted and the speakers unoffered, and
says why in the unit's log. The unit stops with its card and removes the
ready file.

The conf is a bash file; the comment at the top of `cs35l41-protection`
names its keys. Three calibration formats are known: `xiaomi`, a text file per
amplifier as Xiaomi's stock HAL writes it (vili), `pixel`, persist's
`audio/speaker.cal` with six u32 per amplifier (oriole), and `calr`, one
four-byte little-endian CAL_R per amplifier in amplifier order as persist's
`audio/crus_calr.bin` has them (Xiaomi Pad 6 Pro; CAL_STATUS 1, CAL_CHECKSUM
CAL_R + 1, no CAL_AMBIENT override).

`make check` runs shellcheck and `tests/run.sh`, which drives it against a
fake amixer.
