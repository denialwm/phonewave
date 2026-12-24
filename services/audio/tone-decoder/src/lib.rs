//! A person's own tone, ready to ring: a WAV, FLAC, Ogg (Vorbis or Opus) or
//! MP3 file decoded on a thread of its own and looped from memory.
//!
//! Whoever rings must not wait for a file. [`Tone::open`] returns at once,
//! [`Tone::ready`] waits a bounded time for the first quarter of a second, and
//! playing goes on while the rest is decoded. Every failure, a slow disk
//! included, is an error there, before anything sounds: the caller has a tone
//! of its own for that.

mod opus;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use symphonia::core::audio::{AudioBufferRef, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{CODEC_TYPE_NULL, CODEC_TYPE_OPUS, Decoder, DecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::{FormatOptions, Packet};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// What is kept of a file: its first minute, and no more than a minute at
/// 48 kHz takes, 11 MiB.
const SECONDS: usize = 60;
const FRAMES: usize = SECONDS * 48_000;
/// A file is read no further than this, whatever its headers ask for.
const BYTES: u64 = 64 << 20;
/// How much is there before playing starts.
const START: f32 = 0.25;
/// A loop shorter than this is spaced out to [`SPACED`]: a blip is not
/// repeated like a machine gun.
const SHORT: f32 = 1.5;
const SPACED: f32 = 2.0;
/// The end of a tone cut at [`SECONDS`] fades for this long.
const FADE: f32 = 1.0;

/// A tone being decoded, or decoded. Dropping it ends its thread.
pub struct Tone {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Interleaved stereo.
    pcm: Vec<i16>,
    rate: u32,
    /// How much of `pcm` is the tone, once it is whole: a short one has
    /// silence after it.
    own: usize,
    done: bool,
    cancelled: bool,
    error: Option<String>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Tone {
    /// Starts decoding `path`.
    pub fn open(path: &Path) -> Self {
        let shared = Arc::new(Shared::default());
        let (path, theirs) = (path.to_owned(), Arc::clone(&shared));
        let started = std::thread::Builder::new()
            .name("tone-decoder".into())
            .spawn(move || {
                // Also when a decoder panics, or nobody would stop waiting.
                let _end = End(&theirs);
                if let Err(error) = decode(&path, &mut |rate, pcm| theirs.append(rate, pcm)) {
                    theirs.state().error = Some(error);
                }
            });
        if let Err(error) = started {
            let mut state = shared.state();
            state.error = Some(error.to_string());
            state.done = true;
        }
        Self { shared }
    }

    /// Waits until the tone can play, at most until `deadline`, and returns
    /// its sample rate. An error means it never will in time.
    pub fn ready(&self, deadline: Instant) -> Result<u32, String> {
        let mut state = self.shared.state();
        loop {
            let enough = (START * state.rate as f32) as usize * 2;
            if !state.pcm.is_empty() && (state.done || state.pcm.len() >= enough) {
                return Ok(state.rate);
            }
            if state.done {
                let error = state.error.take();
                return Err(error.unwrap_or_else(|| "no sound in it".into()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left == Duration::ZERO {
                return Err("not decoded in time".into());
            }
            state = (self.shared.changed.wait_timeout(state, left))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Fills `out` with stereo samples from sample `at` on and moves it,
    /// around to the start again at the end. Silence where the decoder has
    /// not come yet.
    pub fn read(&self, at: &mut usize, out: &mut [i16]) {
        let state = self.shared.state();
        let mut filled = 0;
        while filled < out.len() {
            if *at >= state.pcm.len() {
                if !state.done || state.pcm.is_empty() {
                    break;
                }
                *at = 0;
            }
            let part = (out.len() - filled).min(state.pcm.len() - *at);
            out[filled..filled + part].copy_from_slice(&state.pcm[*at..*at + part]);
            filled += part;
            *at += part;
        }
        out[filled..].fill(0);
    }

    /// As [`Tone::read`], but once: false when the tone has ended, with
    /// silence after it.
    pub fn read_once(&self, at: &mut usize, out: &mut [i16]) -> bool {
        let state = self.shared.state();
        let own = if state.done {
            state.own
        } else {
            state.pcm.len()
        };
        let part = out.len().min(own.saturating_sub(*at));
        out[..part].copy_from_slice(&state.pcm[*at..*at + part]);
        out[part..].fill(0);
        *at += part;
        !state.done || *at < own
    }
}

impl Drop for Tone {
    fn drop(&mut self) {
        self.shared.state().cancelled = true;
    }
}

impl Shared {
    /// Takes the next samples. False: no more are wanted.
    fn append(&self, rate: u32, pcm: &[i16]) -> bool {
        let mut state = self.state();
        if state.cancelled {
            return false;
        }
        let limit = FRAMES.min(SECONDS * rate as usize) * 2;
        if state.rate == 0 {
            state.rate = rate;
            // Whole at once: growing would copy under the player's feet.
            // Pages never written cost nothing.
            state.pcm.reserve_exact(limit.max(spaced(rate)));
        }
        let room = limit - state.pcm.len();
        let taken = pcm.len().min(room);
        state.pcm.extend_from_slice(&pcm[..taken]);
        if taken == room {
            fade(&mut state.pcm, rate);
        }
        self.changed.notify_all();
        taken < room
    }
}

/// Marks the tone as whole when its thread ends, however it does.
struct End<'a>(&'a Shared);

impl Drop for End<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        let rate = state.rate;
        state.own = state.pcm.len();
        if !state.pcm.is_empty() && state.pcm.len() < (SHORT * rate as f32) as usize * 2 {
            state.pcm.resize(spaced(rate), 0);
        }
        state.done = true;
        self.0.changed.notify_all();
    }
}

/// The samples of [`SPACED`] seconds.
fn spaced(rate: u32) -> usize {
    (SPACED * rate as f32) as usize * 2
}

fn fade(pcm: &mut [i16], rate: u32) {
    let frames = ((FADE * rate as f32) as usize).min(pcm.len() / 2);
    let start = pcm.len() - frames * 2;
    for (i, frame) in pcm[start..].chunks_exact_mut(2).enumerate() {
        let gain = 1.0 - (i + 1) as f32 / frames as f32;
        for sample in frame {
            *sample = (f32::from(*sample) * gain) as i16;
        }
    }
}

/// Decodes `path` into `take`, which gets the sample rate and stereo samples
/// and says whether it wants more. What came before an error stands.
fn decode(path: &Path, take: &mut dyn FnMut(u32, &[i16]) -> bool) -> Result<(), String> {
    let source = Bounded::open(path).map_err(|error| error.to_string())?;
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let options = FormatOptions {
        // Without the silence an MP3 or Opus encoder puts around a loop.
        enable_gapless: true,
        ..Default::default()
    };
    let probed = symphonia::default::get_probe()
        .format(&hint, stream, &options, &MetadataOptions::default())
        .map_err(|error| error.to_string())?;
    let mut format = probed.format;
    let track = (format.tracks().iter())
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or("no sound in it")?;
    let id = track.id;
    let mut codec = Codec::new(&track.codec_params)?;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok(());
            }
            Err(error) => return Err(error.to_string()),
        };
        if packet.track_id() != id {
            continue;
        }
        match codec.decode(&packet, take) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            // One damaged packet; the next may be fine.
            Err(Error::DecodeError(_)) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
}

enum Codec {
    Symphonia(
        Box<dyn Decoder>,
        Option<(SignalSpec, SampleBuffer<i16>)>,
        Vec<i16>,
    ),
    Opus(opus::Decoder),
}

impl Codec {
    fn new(params: &symphonia::core::codecs::CodecParameters) -> Result<Self, String> {
        if params.codec == CODEC_TYPE_OPUS {
            let header = params.extra_data.as_deref().unwrap_or_default();
            return opus::Decoder::new(header, params.n_frames).map(Self::Opus);
        }
        symphonia::default::get_codecs()
            .make(params, &DecoderOptions::default())
            .map(|decoder| Self::Symphonia(decoder, None, Vec::new()))
            .map_err(|error| error.to_string())
    }

    /// Decodes one packet into `take` and returns its answer.
    fn decode(
        &mut self,
        packet: &Packet,
        take: &mut dyn FnMut(u32, &[i16]) -> bool,
    ) -> Result<bool, Error> {
        match self {
            Self::Opus(decoder) => {
                let pcm = decoder.decode(packet)?;
                Ok(pcm.is_empty() || take(opus::RATE, pcm))
            }
            Self::Symphonia(decoder, samples, stereo) => {
                let decoded: AudioBufferRef = decoder.decode(packet)?;
                if decoded.frames() == 0 {
                    return Ok(true);
                }
                let spec = *decoded.spec();
                if !(4_000..=192_000).contains(&spec.rate) {
                    return Err(Error::Unsupported("sample rate"));
                }
                // The shape of a stream is one tone's; another would play at
                // the wrong speed.
                if samples.as_ref().is_some_and(|(first, _)| *first != spec) {
                    return Err(Error::Unsupported("a second format in one file"));
                }
                let needed = decoded.frames() * spec.channels.count();
                if (samples.as_ref()).is_none_or(|(_, buffer)| buffer.capacity() < needed) {
                    let frames = decoded.capacity() as u64;
                    *samples = Some((spec, SampleBuffer::new(frames, spec)));
                }
                let Some((_, buffer)) = samples else {
                    return Ok(true);
                };
                buffer.copy_interleaved_ref(decoded);
                to_stereo(buffer.samples(), spec.channels.count(), stereo);
                Ok(take(spec.rate, stereo))
            }
        }
    }
}

/// Puts interleaved samples of `channels` on two: one on both, more by their
/// front pair and the centre between them.
fn to_stereo(pcm: &[i16], channels: usize, stereo: &mut Vec<i16>) {
    stereo.clear();
    match channels {
        0 => {}
        1 => stereo.extend(pcm.iter().flat_map(|&x| [x, x])),
        2 => stereo.extend_from_slice(pcm),
        _ => stereo.extend(pcm.chunks_exact(channels).flat_map(|frame| {
            let mix = |x: i16| ((i32::from(x) * 10 + i32::from(frame[2]) * 7) / 17) as i16;
            [mix(frame[0]), mix(frame[1])]
        })),
    }
}

/// A regular file that reads at most [`BYTES`]: symphonia takes the size of a
/// picture or a comment from the file's word.
struct Bounded {
    file: File,
    length: u64,
    left: u64,
}

impl Bounded {
    fn open(path: &Path) -> io::Result<Self> {
        // Non-blocking, so a pipe with no writer is refused below, not waited for.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let about = file.metadata()?;
        if !about.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        Ok(Self {
            file,
            length: about.len(),
            left: BYTES,
        })
    }
}

impl Read for Bounded {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let most = out
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let read = self.file.read(&mut out[..most])?;
        self.left -= read as u64;
        Ok(read)
    }
}

impl Seek for Bounded {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

impl MediaSource for Bounded {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

#[cfg(test)]
mod tests;
