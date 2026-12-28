# tfadsp-calibration

Hands the speaker protection that NXP's TFA DSP module runs on the ADSP,
through AudioReach, the phone's factory speaker resistance (Re25), as stock
does each time it opens the speaker. Until it does, the module protects the
speakers with the Re25 its topology carries, the ACDB's nominal value.

Each sound card's control device starts `tfadsp-calibration@controlCN`
(`packaging/70-tfadsp-calibration.rules`). It runs only on a phone whose boot
image's tail has `tfadsp-calibration.conf`, and sets up only the card the
conf names. It reads each channel's Re25 from the factory calibration on
persist, checks it against the conf's range, and writes it to the module's
parameter control as the module's `SET_RE25C` command (`00 81 05`, then each
channel's ohm in Q8.16, big endian) in its command parameter `0x1800B921`.

The kernel keeps what the control sets and sends it again whenever the
module's graph opens (linux-perpetua, "ASoC: qcom: audioreach: keep the
parameters a module parameter control sets"). On a kernel without that, the
control takes parameters only while the speaker plays; the program says so
in the unit's log, and the topology's Re25 stays. A missing or bad
calibration also leaves the topology's Re25 and is logged.

The conf, `key = value` lines:

| Key | |
|---|---|
| `card` | the card's id (`/proc/asound/cardN/id`) |
| `control` | the TFA DSP module's parameter control |
| `instance` | the module's instance ID |
| `calibration` | the calibration file's format |
| `calibration_file` | the file, an absolute path |
| `channels` | the speakers, at most 4 |
| `min_mohm`, `max_mohm` | the range a factory Re25 must be in |

One calibration format is known: `oplus`, OPLUS's `media/tfa_cali.bin` on
persist, a right-aligned decimal field of ten characters per channel, in
milliohm.

`make check` runs `tests/test_tfadsp`.
