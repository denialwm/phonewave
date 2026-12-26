//! Denial's own tones, as code: ringtones, notification sounds and alarms,
//! made from sines when they are played. There are no sound files.
//!
//! In a setting a tone of these is `denial:` and its name, such as
//! `denial:Tide`. A name belongs to one tone, whatever its kind.

mod alarms;
mod denial;
mod loudness;
mod notifications;
pub mod player;
mod pulse;
mod ringtones;
pub mod settings;
mod shared;
mod synth;

/// Frames a second of every tone.
pub const SAMPLE_RATE: u32 = 48_000;
/// Every tone is interleaved stereo.
pub const CHANNELS: u8 = 2;

/// What a tone of these starts with in a setting.
pub const PREFIX: &str = "denial:";

/// What a call rings with when nothing else is picked.
pub const RINGTONE: &str = "Denial";

/// A tone's name and what makes it.
type Entry = (&'static str, fn() -> Vec<i16>);

/// Loops for calls.
const RINGTONES: [Entry; 11] = [
    (RINGTONE, denial::denial),
    ("Arcade", ringtones::arcade),
    ("Aurora", ringtones::aurora),
    ("Carousel", ringtones::carousel),
    ("Comet", ringtones::comet),
    ("Harbor", ringtones::harbor),
    ("Lantern", ringtones::lantern),
    ("Meadow", ringtones::meadow),
    ("Night Train", ringtones::night_train),
    ("Telephone", ringtones::telephone),
    ("Tide", ringtones::tide),
];

/// Short sounds for messages and notifications.
const NOTIFICATIONS: [Entry; 14] = [
    ("Message", notifications::message),
    ("Notification", notifications::notification),
    ("Bloom", notifications::bloom),
    ("Bubble", notifications::bubble),
    ("Chirp", notifications::chirp),
    ("Drop", notifications::drop),
    ("Glass", notifications::glass),
    ("Hum", notifications::hum),
    ("Knock", notifications::knock),
    ("Pebble", notifications::pebble),
    ("Ping", notifications::ping),
    ("Ripple", notifications::ripple),
    ("Spark", notifications::spark),
    ("Token", notifications::token),
];

/// Loops for alarms.
const ALARMS: [Entry; 6] = [
    ("Dawn", alarms::dawn),
    ("Bells", alarms::bells),
    ("Chime", alarms::chime),
    ("Classic", alarms::classic),
    ("Horizon", alarms::horizon),
    ("Pulse", alarms::pulse),
];

/// What tones are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ringtones,
    Notifications,
    Alarms,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Ringtones, Kind::Notifications, Kind::Alarms];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Ringtones => "ringtones",
            Kind::Notifications => "notifications",
            Kind::Alarms => "alarms",
        }
    }

    fn entries(self) -> &'static [Entry] {
        match self {
            Kind::Ringtones => &RINGTONES,
            Kind::Notifications => &NOTIFICATIONS,
            Kind::Alarms => &ALARMS,
        }
    }

    /// The names of its tones, the default first.
    pub fn tones(self) -> impl Iterator<Item = &'static str> {
        self.entries().iter().map(|(name, _)| *name)
    }
}

/// Makes the tone called `name`: interleaved stereo, 16 bit. A ringtone and
/// an alarm go around without a seam. None when there is no such tone.
pub fn make(name: &str) -> Option<Vec<i16>> {
    Kind::ALL
        .into_iter()
        .flat_map(Kind::entries)
        .find(|(known, _)| *known == name)
        .map(|(_, make)| make())
}

#[cfg(test)]
mod tests;
