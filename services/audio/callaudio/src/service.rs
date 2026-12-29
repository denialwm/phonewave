//! The `org.callaudio.CallAudio1` interface and the profile switching.

use zbus::fdo;

use crate::native::{self, Card};
use crate::ringback::{self, AudioMode};

/// The UCM verb a card plays calls with.
pub const VERB: &str = "Voice Call";

/// The normal UCM verb, used to route local ringback to the earpiece.
const HIFI: &str = "HiFi";

/// The UCM device of the earpiece, by the UCM's naming rules.
const EARPIECE: &str = "Earpiece";

/// The UCM device of the loudspeaker, by the UCM's naming rules.
const SPEAKER: &str = "Speaker";

/// A device's capture PCM that must run, unread, while the call is on it.
const HOLD: &str = "HoldCapturePCM";

/// The verb's voice PCM, held prepared in both directions for the whole call.
const CALL_PCM: &str = "CallPCM";

/// The verb's profile: named for it, or for it and a combination of its
/// devices, "Voice Call (Earpiece, Mic)", when some conflict.
fn is_voice_profile(name: &str) -> bool {
    name.strip_prefix(VERB)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
}

pub struct CallAudio {
    card: Card,
    /// The profile to go back to; set while call audio runs.
    previous: Option<String>,
    /// The call plays on the loudspeaker.
    speaker: bool,
    /// The loudspeaker's `HoldCapturePCM`, while the call is on it.
    hold: Option<native::Hold>,
    /// The verb's `CallPCM`, while call audio runs.
    call: Option<native::CallHold>,
    /// The profile replaced by `HiFi` (`Earpiece`) while local ringback plays.
    ringback_previous: Option<String>,
    /// Local ringback tone while an outgoing call alerts without early media.
    ringback: Option<native::RingbackTone>,
}

impl CallAudio {
    pub fn new(card: Card) -> Self {
        CallAudio {
            card,
            previous: None,
            speaker: false,
            hold: None,
            call: None,
            ringback_previous: None,
            ringback: None,
        }
    }

    pub fn active(&self) -> bool {
        self.previous.is_some()
    }

    /// Restores the profile that local ringback temporarily replaced.
    fn restore_ringback_profile(&mut self) {
        let Some(previous) = self.ringback_previous.take() else {
            return;
        };
        if is_voice_profile(&previous) {
            return;
        }
        if let Err(e) = native::set_profile(self.card.index, &previous) {
            eprintln!("cannot switch card back to \"{previous}\" after ringback: {e}");
        } else {
            eprintln!("local ringback off, card back on \"{previous}\"");
        }
    }

    /// Applies the requested audio mode (idle, local ringback, or Voice Call);
    /// returns true when `Active` changed.
    pub fn follow(&mut self, mode: AudioMode, mcc: Option<u16>) -> bool {
        // Release local ringback before switching profiles so HiFi closes cleanly.
        if mode != AudioMode::LocalRingback && self.ringback.take().is_some() {
            eprintln!("local ringback tone off");
        }

        let want_voice = mode == AudioMode::VoiceCall;
        let changed = match (want_voice, self.previous.take()) {
            (true, None) => {
                let before_ringback = self.ringback_previous.take();
                match native::set_profile(self.card.index, VERB) {
                    Ok(previous) => {
                        let restore = before_ringback.unwrap_or(previous);
                        eprintln!(
                            "call audio on, card {} was on \"{restore}\"",
                            self.card.index
                        );
                        self.previous = Some(restore);
                        self.call = self.hold_call();
                        true
                    }
                    Err(e) => {
                        eprintln!("cannot switch card {} to \"{VERB}\": {e}", self.card.index);
                        self.ringback_previous = before_ringback;
                        self.restore_ringback_profile();
                        false
                    }
                }
            }
            (false, Some(previous)) => {
                // The next call starts on the earpiece.
                self.speaker = false;
                self.hold = None;
                self.call = None;
                // The next recording starts with the microphone on.
                if !self.card.mute.is_empty()
                    && let Err(e) = native::set(self.card.index, &self.card.mute, 1)
                {
                    eprintln!("cannot unmute: {e}");
                }
                if is_voice_profile(&previous) {
                    // Left over from an earlier run: WirePlumber's choice stays.
                    eprintln!("call audio off, card was already on \"{VERB}\"");
                } else if let Err(e) = native::set_profile(self.card.index, &previous) {
                    eprintln!("cannot switch card back to \"{previous}\": {e}");
                } else {
                    eprintln!("call audio off, card back on \"{previous}\"");
                }
                true
            }
            (_, previous) => {
                self.previous = previous;
                false
            }
        };

        if mode == AudioMode::Idle {
            self.restore_ringback_profile();
        }

        if mode == AudioMode::LocalRingback && !self.active() && self.ringback.is_none() {
            if self.ringback_previous.is_none() {
                match native::set_profile_with(self.card.index, HIFI, EARPIECE) {
                    Ok(previous) => {
                        eprintln!(
                            "local ringback on \"{HIFI}\" ({EARPIECE}), card {} was on \"{previous}\"",
                            self.card.index
                        );
                        self.ringback_previous = Some(previous);
                    }
                    Err(e) => {
                        eprintln!(
                            "cannot switch card {} to \"{HIFI}\" with \"{EARPIECE}\": {e}",
                            self.card.index
                        );
                    }
                }
            }

            let spec = ringback::tone_for_mcc(mcc);
            let (burst, cycle) = ringback::render_tone(spec);
            match native::RingbackTone::start(&burst, cycle, ringback::SAMPLE_RATE) {
                Ok(tone) => {
                    eprintln!("local ringback tone on ({})", spec.label);
                    self.ringback = Some(tone);
                }
                Err(e) => {
                    eprintln!("cannot start local ringback tone: {e}");
                    self.restore_ringback_profile();
                }
            }
        }

        changed
    }

    /// Prepares the verb's `CallPCM`, if it names one. The kernel starts the
    /// call once it is prepared and routed; the profile's routes may come a
    /// moment after the switch, so it is tried a few times.
    fn hold_call(&self) -> Option<native::CallHold> {
        let pcm = match native::device_value(self.card.index, VERB, "", CALL_PCM) {
            Ok(pcm) if !pcm.is_empty() => pcm,
            Ok(_) => return None,
            Err(e) => {
                eprintln!("cannot read {VERB}'s {CALL_PCM}: {e}");
                return None;
            }
        };
        let mut tries = 5;
        loop {
            match native::CallHold::new(&pcm) {
                Ok(call) => {
                    eprintln!("holding {pcm} for the call");
                    return Some(call);
                }
                Err(e) if tries > 1 => {
                    tries -= 1;
                    eprintln!("cannot hold {pcm} yet: {e}");
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => {
                    eprintln!("cannot hold {pcm}: {e}");
                    return None;
                }
            }
        }
    }

    /// Starts the loudspeaker's `HoldCapturePCM`, if it names one. The call
    /// plays without it, but the echo canceller may lack its reference.
    fn hold_speaker(&self) -> Option<native::Hold> {
        let pcm = match native::device_value(self.card.index, VERB, SPEAKER, HOLD) {
            Ok(pcm) if !pcm.is_empty() => pcm,
            Ok(_) => return None,
            Err(e) => {
                eprintln!("cannot read {SPEAKER}'s {HOLD}: {e}");
                return None;
            }
        };
        match native::Hold::new(&pcm) {
            Ok(hold) => {
                eprintln!("holding {pcm} on the loudspeaker");
                Some(hold)
            }
            Err(e) => {
                eprintln!("cannot hold {pcm}: {e}");
                None
            }
        }
    }

    fn control(&self, id: &str) -> fdo::Result<native::Control> {
        if id.is_empty() {
            return Err(fdo::Error::NotSupported(format!(
                "the \"{VERB}\" verb names no such control"
            )));
        }
        native::get(self.card.index, id).map_err(|e| fdo::Error::IOError(e.to_string()))
    }
}

#[zbus::interface(name = "org.callaudio.CallAudio1")]
impl CallAudio {
    /// The card is on its voice call profile.
    #[zbus(property, name = "Active")]
    fn active_property(&self) -> bool {
        self.active()
    }

    /// Call volume, 0 to VolumeMax; kept between calls.
    #[zbus(property)]
    fn volume(&self) -> fdo::Result<u32> {
        let control = self.control(&self.card.volume)?;
        Ok((control.value - control.min) as u32)
    }

    #[zbus(property)]
    fn set_volume(&mut self, level: u32) -> fdo::Result<()> {
        let control = self.control(&self.card.volume)?;
        let value = control.min + i64::from(level);
        if value > control.max {
            return Err(fdo::Error::InvalidArgs(format!(
                "volume {level} is above {}",
                control.max - control.min
            )));
        }
        native::set(self.card.index, &self.card.volume, value)
            .map_err(|e| fdo::Error::IOError(e.to_string()))
    }

    #[zbus(property)]
    fn volume_max(&self) -> fdo::Result<u32> {
        let control = self.control(&self.card.volume)?;
        Ok((control.max - control.min) as u32)
    }

    /// The microphone is off for the other side. Each call starts unmuted.
    #[zbus(property)]
    fn muted(&self) -> fdo::Result<bool> {
        if !self.active() {
            return Ok(false);
        }
        Ok(self.control(&self.card.mute)?.value == 0)
    }

    #[zbus(property)]
    fn set_muted(&mut self, muted: bool) -> fdo::Result<()> {
        if !self.active() {
            return Err(fdo::Error::Failed("no call".into()));
        }
        self.control(&self.card.mute)?;
        native::set(self.card.index, &self.card.mute, i64::from(!muted))
            .map_err(|e| fdo::Error::IOError(e.to_string()))
    }

    /// The call plays on the loudspeaker, else the earpiece (the verb's
    /// best-ranked profile). Each call starts on the earpiece.
    #[zbus(property)]
    fn speaker(&self) -> bool {
        self.active() && self.speaker
    }

    #[zbus(property)]
    fn set_speaker(&mut self, speaker: bool) -> fdo::Result<()> {
        if !self.active() {
            return Err(fdo::Error::Failed("no call".into()));
        }
        if speaker == self.speaker {
            return Ok(());
        }
        let result = if speaker {
            native::set_profile_with(self.card.index, VERB, SPEAKER)
        } else {
            native::set_profile(self.card.index, VERB)
        };
        match result {
            Ok(_) => {
                eprintln!(
                    "call audio on the {}",
                    if speaker { "loudspeaker" } else { "earpiece" }
                );
                self.speaker = speaker;
                self.hold = if speaker { self.hold_speaker() } else { None };
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(fdo::Error::NotSupported(format!(
                    "card {} has no \"{VERB}\" profile with a \"{SPEAKER}\"",
                    self.card.index
                )))
            }
            Err(e) => Err(fdo::Error::IOError(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_voice_profiles() {
        assert!(is_voice_profile("Voice Call"));
        assert!(is_voice_profile("Voice Call (Earpiece, Mic)"));
        assert!(!is_voice_profile("Voice Calls"));
        assert!(!is_voice_profile("HiFi (Mic, Speaker)"));
    }
}
