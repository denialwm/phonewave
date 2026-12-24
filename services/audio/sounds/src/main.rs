//! Plays sounds for programs that do not do it themselves: deniald's
//! notifications, denial-clockd's alarms and the tones tried in Settings.
//!
//! - `denial-sounds list ringtones|notifications|alarms`: the names of
//!   Denial's own tones, one a line, the default first.
//! - `denial-sounds play ringtone|notification|alarm TONE`: plays TONE once,
//!   one of Denial's own by name or a file by its absolute path.
//! - `denial-sounds pipe ringtone|notification|alarm RATE`: plays what comes
//!   on the standard input, 16 bit stereo at RATE, until that ends.
//!
//! A sound has the volume Denial's settings have for its kind, whatever the
//! media volume is, and follows it while it plays. SIGTERM ends it. Never end
//! it with SIGKILL: the output may be raised for it.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use denial_sounds::player::{Player, Role, Sound, restore};
use denial_sounds::settings::Volume;
use denial_sounds::{Kind, make};
use tone_decoder::Tone;

/// How soon a file must be ready to play.
const READY: Duration = Duration::from_secs(1);
/// How soon a changed volume, and the end of the sound, are noticed.
const NOTICE: Duration = Duration::from_millis(50);
/// How often another output is noticed.
const FOLLOW: Duration = Duration::from_secs(1);
/// An output that cannot be put back is tried this often, half a second apart.
const TRIES: u32 = 10;

const USAGE: &str = "usage: denial-sounds list ringtones|notifications|alarms
       denial-sounds play ringtone|notification|alarm TONE
       denial-sounds pipe ringtone|notification|alarm RATE";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let done = match arguments[..] {
        ["list", kind] => list(kind),
        ["play", role, tone] => role_of(role).and_then(|role| play(role, || once(tone))),
        ["pipe", role, rate] => role_of(role).and_then(|role| play(role, || piped(rate))),
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("denial-sounds: {error}");
            ExitCode::FAILURE
        }
    }
}

fn list(kind: &str) -> Result<(), String> {
    let kind = Kind::ALL
        .into_iter()
        .find(|known| known.name() == kind)
        .ok_or_else(|| format!("no kind {kind}: ringtones, notifications or alarms"))?;
    let names: String = kind.tones().flat_map(|name| [name, "\n"]).collect();
    io::stdout()
        .write_all(names.as_bytes())
        .map_err(|error| error.to_string())
}

fn role_of(name: &str) -> Result<Role, String> {
    Role::ALL
        .into_iter()
        .find(|role| role.name() == name)
        .ok_or_else(|| USAGE.into())
}

/// The tone called `tone`, once.
fn once(tone: &str) -> Result<Sound, String> {
    if tone.starts_with('/') {
        let file = Tone::open(Path::new(tone));
        let rate = file
            .ready(Instant::now() + READY)
            .map_err(|error| format!("{tone}: {error}"))?;
        return Ok(Sound::file(file, rate).once());
    }
    let pcm = make(tone).ok_or_else(|| format!("no tone {tone}"))?;
    Ok(Sound::tone(Arc::from(pcm)).once())
}

fn piped(rate: &str) -> Result<Sound, String> {
    let rate = rate
        .parse()
        .ok()
        .filter(|rate| (4_000..=192_000).contains(rate))
        .ok_or_else(|| format!("no sample rate: {rate}"))?;
    let input = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    Sound::pipe(File::from(input), rate).map_err(|error| error.to_string())
}

fn play(role: Role, sound: impl FnOnce() -> Result<Sound, String>) -> Result<(), String> {
    // Before any thread starts: they all keep these signals waiting for us.
    let signals = Signals::block();
    let mut wanted = Volume::of(role);
    let mut volume = wanted.read();
    // Silent: nothing else needs to be, too.
    if volume <= 0.0 {
        return Ok(());
    }
    let mut player = Player::start(sound()?, role, volume)?;
    let mut followed = Instant::now();
    while !player.ended() && !signals.within(NOTICE) {
        let now = wanted.read();
        if now != volume || followed.elapsed() >= FOLLOW {
            volume = now;
            followed = Instant::now();
            player.set_volume(volume);
        }
    }
    if !player.stop() {
        for _ in 0..TRIES {
            std::thread::sleep(Duration::from_millis(500));
            if restore() {
                return Ok(());
            }
        }
        return Err("could not put the output back".into());
    }
    Ok(())
}

/// The signals that end a sound.
struct Signals(libc::sigset_t);

impl Signals {
    fn block() -> Self {
        // SAFETY: the set is initialized before it is used, and only this
        // thread exists yet.
        unsafe {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            Self(set)
        }
    }

    /// Waits for one, at most for `time`.
    fn within(&self, time: Duration) -> bool {
        let time = libc::timespec {
            tv_sec: 0,
            tv_nsec: time.subsec_nanos().into(),
        };
        // SAFETY: a set and a time that live as long as the call.
        unsafe { libc::sigtimedwait(&self.0, std::ptr::null_mut(), &time) >= 0 }
    }
}
