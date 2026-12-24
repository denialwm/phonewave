//! Writes Denial's tones: `denial-sounds FOLDER` puts `ringtones/`,
//! `notifications/` and `alarms/` in FOLDER. It runs on the computer that
//! builds the package; a phone gets the files.

mod alarms;
mod loudness;
mod notifications;
mod ringtones;
mod synth;
mod wav;

/// calls-manager's built-in ringtone, from its own source: `Denial.wav` is
/// what a phone without this package rings with.
#[path = "../../../modem/calls-manager/src/ringtone.rs"]
#[allow(dead_code)]
mod built_in_ringtone;

use std::path::Path;
use std::process::ExitCode;

/// A tone's name and what makes it.
type Entry = (&'static str, fn() -> Vec<i16>);

const RINGTONES: [Entry; 8] = [
    ("Denial", || built_in_ringtone::Ringtone::generate().pcm),
    ("Aurora", ringtones::aurora),
    ("Carousel", ringtones::carousel),
    ("Lantern", ringtones::lantern),
    ("Meadow", ringtones::meadow),
    ("Night Train", ringtones::night_train),
    ("Telephone", ringtones::telephone),
    ("Tide", ringtones::tide),
];

const NOTIFICATIONS: [Entry; 8] = [
    ("Message", notifications::message),
    ("Notification", notifications::notification),
    ("Bloom", notifications::bloom),
    ("Drop", notifications::drop),
    ("Glass", notifications::glass),
    ("Knock", notifications::knock),
    ("Pebble", notifications::pebble),
    ("Spark", notifications::spark),
];

const ALARMS: [Entry; 6] = [
    ("Dawn", alarms::dawn),
    ("Chime", alarms::chime),
    ("Bells", alarms::bells),
    ("Pulse", alarms::pulse),
    ("Classic", alarms::classic),
    ("Horizon", alarms::horizon),
];

fn main() -> ExitCode {
    let Some(folder) = std::env::args_os().nth(1) else {
        eprintln!("usage: denial-sounds FOLDER");
        return ExitCode::FAILURE;
    };
    let folder = Path::new(&folder);
    for (kind, tones) in [
        ("ringtones", &RINGTONES[..]),
        ("notifications", &NOTIFICATIONS[..]),
        ("alarms", &ALARMS[..]),
    ] {
        let folder = folder.join(kind);
        for (name, make) in tones {
            let file = folder.join(format!("{name}.wav"));
            let written = std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::write(&file, wav::encode(&make())));
            if let Err(error) = written {
                eprintln!("denial-sounds: {}: {error}", file.display());
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests;
