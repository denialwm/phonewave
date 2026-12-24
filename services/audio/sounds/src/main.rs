//! Plays Denial's tones for programs that do not have them built in: deniald
//! for notifications and Settings for a tone being tried.
//!
//! - `denial-sounds list ringtones|notifications|alarms`: the names, one a
//!   line, the default first.
//! - `denial-sounds play NAME [OPTION...]`: becomes `pw-play` with these
//!   options, playing that tone once.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

use denial_sounds::{CHANNELS, Kind, SAMPLE_RATE, make};

const PLAYER: &str = "pw-play";

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next().unwrap_or_default();
    let what = arguments.next().unwrap_or_default();
    let done = match (command.to_str(), what.to_str()) {
        (Some("list"), Some(kind)) => list(kind),
        (Some("play"), Some(name)) => play(name, arguments),
        _ => Err("usage: denial-sounds list KIND | play NAME [PW-PLAY OPTION...]".into()),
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

/// Returns only when it could not play.
fn play(name: &str, options: impl Iterator<Item = OsString>) -> Result<(), String> {
    let pcm = make(name).ok_or_else(|| format!("no tone {name}"))?;
    let memory = in_memory(&pcm).map_err(|error| format!("{name}: {error}"))?;
    // It takes this process's place: whoever ends that ends the sound.
    let error = Command::new(PLAYER)
        .args(options)
        .args(["--raw", "--format=s16"])
        .arg(format!("--rate={SAMPLE_RATE}"))
        .arg(format!("--channels={CHANNELS}"))
        .arg(format!("/proc/self/fd/{}", memory.as_raw_fd()))
        .exec();
    Err(format!("{PLAYER}: {error}"))
}

/// The samples in a file without a name or a disk, which the player inherits.
fn in_memory(pcm: &[i16]) -> io::Result<File> {
    // SAFETY: a valid name and no flags: not closed when the player starts.
    let fd = unsafe { libc::memfd_create(c"denial-sound".as_ptr(), 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is new and nothing else owns it.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    file.write_all(&bytes)?;
    Ok(file)
}
