//! What a video needs before it becomes the wallpaper: whether this device
//! plays it, and a picture of its first frame.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use crate::mp4::{Codec, Track};
use crate::nv12::Rgb;
use crate::refusal::{Refusal, chinese};
use crate::{Need, open_decoder, v4l2};

/// How long the decoder has for its first frame.
const FRAME_WITHIN: Duration = Duration::from_secs(8);
/// How long before a call into a driver counts as stuck.
const STUCK_AFTER: Duration = Duration::from_secs(12);

/// Whether this device plays `track`, by what its decoder says of itself.
pub fn check(track: &Track) -> Result<(), Refusal> {
    if v4l2::check(track)? {
        return Ok(());
    }
    #[cfg(target_arch = "x86_64")]
    if crate::vaapi::check(track, crate::compositor_device())? {
        return Ok(());
    }
    Err(Refusal::NoDecoder(track.codec.name()))
}

/// What Settings may show of a video, as a line of JSON.
pub fn describe(track: &Track) -> String {
    let (width, height) = track.upright_size();
    let interval = track.frame_interval.as_secs_f64();
    format!(
        r#"{{"codec":"{}","width":{width},"height":{height},"fps":{:.2},"seconds":{:.2}}}"#,
        match track.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        },
        1.0 / interval,
        track.frames() as f64 * interval,
    )
}

/// Writes the first frame `track` shows to `out`, upright and at most
/// `longest` pixels long.
pub fn still(track: &Track, out: &Path, longest: Option<u32>) -> Result<(), Refusal> {
    // The decoder is closed before the slow part.
    let frame = first_frame(track).map_err(|error| Refusal::of_decoder(&error))?;
    let picture = frame.upright(track.transform, longest);
    save(&picture, out).map_err(|error| {
        detail(&error);
        Refusal::NotSaved
    })
}

fn first_frame(track: &Track) -> io::Result<crate::nv12::Nv12> {
    #[cfg(target_arch = "x86_64")]
    let device = crate::compositor_device();
    #[cfg(not(target_arch = "x86_64"))]
    let device = None;
    let mut decoder = open_decoder(track, device, Need::OneFrame)?;
    let deadline = Instant::now() + FRAME_WITHIN;
    loop {
        decoder.advance(track)?;
        if let Some(index) = decoder.next_frame(track)? {
            let color = decoder.picture(index).color.or(track.color);
            return Ok(decoder.read(index)?.described(color));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Refusal::Timeout.into());
        }
        if let Some(mut poll) = decoder.poll() {
            // SAFETY: one valid pollfd.
            let polled = unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32 + 1) };
            if polled > 0 && poll.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                // An error that stays would keep this loop from resting.
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

/// Writes `picture` as a PNG beside `out`, then puts it in its place.
fn save(picture: &Rgb, out: &Path) -> io::Result<()> {
    let name = out
        .file_name()
        .ok_or_else(|| io::Error::other("no file name"))?;
    let mut beside = OsString::from(".");
    beside.push(name);
    beside.push(format!(".{}", std::process::id()));
    let beside = out.with_file_name(beside);
    let written = write_png(picture, &beside).and_then(|()| fs::rename(&beside, out));
    if written.is_err() {
        let _ = fs::remove_file(&beside);
    }
    written
}

fn write_png(picture: &Rgb, path: &Path) -> io::Result<()> {
    let mut file = BufWriter::new(File::create(path)?);
    let mut encoder = png::Encoder::new(&mut file, picture.width, picture.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&picture.pixels)?;
    writer.finish()?;
    file.flush()?;
    // The rename must not reach the disk before the picture does.
    file.get_ref().sync_data()
}

/// What went wrong underneath, for someone who runs this by hand: anyone
/// else gets the one sentence.
fn detail(error: &dyn std::error::Error) {
    if io::IsTerminal::is_terminal(&io::stderr()) {
        eprintln!("video-wallpaper: {error}");
    }
}

impl Refusal {
    /// What an error of the decoder means for the person.
    fn of_decoder(error: &io::Error) -> Self {
        if let Some(refusal) = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
        {
            return refusal.clone();
        }
        detail(error);
        match error.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Self::Damaged,
            _ => Self::NotDecoded,
        }
    }
}

/// Ends the program with a sentence when a driver does not come back. The
/// kernel then closes the decoder. Ends when it is dropped.
pub struct Watchdog(#[allow(dead_code)] SyncSender<()>);

impl Watchdog {
    pub fn start() -> Self {
        let (sender, receiver) = mpsc::sync_channel::<()>(0);
        thread::spawn(move || {
            if receiver.recv_timeout(STUCK_AFTER) == Err(RecvTimeoutError::Timeout) {
                eprintln!("{}", Refusal::Timeout.sentence(chinese()));
                // SAFETY: ends the program without waiting for its threads.
                unsafe { libc::_exit(1) };
            }
        });
        Self(sender)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_replaces_the_one_before_or_leaves_it() {
        let folder = std::env::temp_dir().join(format!("video-wallpaper-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let out = folder.join("静 still.png");
        fs::write(&out, "before").unwrap();
        let picture = Rgb {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 0, 0, 255],
        };
        save(&picture, &out).unwrap();
        assert!(fs::read(&out).unwrap().starts_with(b"\x89PNG"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        // A picture that cannot be written leaves nothing behind.
        let short = Rgb {
            pixels: vec![0; 3],
            ..picture
        };
        assert!(save(&short, &folder.join("other.png")).is_err());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }
}
