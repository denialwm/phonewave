//! Plays a call's, a notification's or an alarm's sound at a volume of its
//! own, whatever the media volume is.
//!
//! Everything on an output goes through its one volume, the media volume. A
//! sound louder than that has louder samples, by as much as the output turns
//! them down: the server mixes in floating point and only the output makes
//! whole numbers, so nothing is cut. The output stays as it is, and so does
//! what else plays, unless a call or an alarm mutes it.
//!
//! An output at 0 lets nothing through, so it gets [`FLOOR`] meanwhile, at
//! which the rest is still silent. Never raise it further: a call can take the
//! output away as it is being put back, and it returns as it was then.
//!
//! Headphones over Bluetooth apply the volume themselves, after the samples
//! are whole numbers. Only a call or an alarm raises those, as far as it needs.
//!
//! Several sounds may play at once, of several programs: [`crate::shared`]
//! has who raised what, and the last to end puts it back.
//!
//! Nothing here stays connected once a sound has ended.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CStr, CString, c_int, c_void};
use std::fs::File;
use std::io::Read;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tone_decoder::Tone;

use crate::pulse::*;
use crate::shared::{Before, Muted, Shared};
use crate::{CHANNELS, SAMPLE_RATE};

/// How long a change of volume takes, the beginning and the end included: no
/// clicks.
const RAMP: Duration = Duration::from_millis(15);
/// How much sound of a pipe waits here.
const PIPED: Duration = Duration::from_millis(250);
/// What an output at 0 is given for a sound to be heard on it. Volumes are
/// cubic, so the rest is at -120 dB there: nobody hears it.
const FLOOR: f64 = 0.01;
/// Outputs round their volume; this close is the same.
const CLOSE: f64 = 0.002;
/// How long the session manager may take to note or to apply a stream's mute,
/// or an output's volume.
const NOTED: Duration = Duration::from_millis(150);
/// How long a mute takes to be heard: what the server mixes ahead, which is
/// little while this plays. Headphones raised sooner let the rest through.
const MUTED: Duration = Duration::from_millis(80);
/// How long headphones may take to be as quiet as they are told, over
/// Bluetooth, before the rest is heard on them again.
const LOWERED: Duration = Duration::from_millis(300);
/// How often to call [`Player::set_volume`] while a sound plays: it notices
/// another output, and one whose volume has changed.
pub const FOLLOW: Duration = Duration::from_millis(200);
/// What the session manager knows a stream by, to give the next one like it
/// the same mute.
const KNOWN_BY: [&CStr; 5] = [
    c"media.role",
    c"application.id",
    c"application.name",
    c"media.name",
    c"node.name",
];

/// What a sound is for. Each has a volume of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Ringtone,
    Notification,
    Alarm,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Ringtone, Role::Notification, Role::Alarm];

    pub fn name(self) -> &'static str {
        match self {
            Role::Ringtone => "ringtone",
            Role::Notification => "notification",
            Role::Alarm => "alarm",
        }
    }

    /// Whose sound it is, as a mixer shows it.
    fn program(self) -> &'static CStr {
        match self {
            Role::Ringtone => c"Calls",
            Role::Notification => c"Notifications",
            Role::Alarm => c"Clock",
        }
    }

    /// Whether everything else is silent while it sounds, and it raises
    /// headphones that apply the volume themselves.
    fn rings(self) -> bool {
        self != Role::Notification
    }
}

/// Something to play, in stereo.
pub struct Sound {
    pub source: Source,
    pub rate: u32,
    /// It plays once and does not go around.
    once: bool,
}

/// Where its samples are.
pub enum Source {
    Tone(Arc<[i16]>),
    File(Tone),
    Pipe(Arc<Pipe>),
}

impl Sound {
    /// One of Denial's own tones, going around.
    pub fn tone(pcm: Arc<[i16]>) -> Self {
        Self {
            source: Source::Tone(pcm),
            rate: SAMPLE_RATE,
            once: false,
        }
    }

    /// A file's tone that is ready, and its sample rate, going around.
    pub fn file(tone: Tone, rate: u32) -> Self {
        Self {
            source: Source::File(tone),
            rate,
            once: false,
        }
    }

    /// Samples as they come out of `pipe`, 16 bit stereo, until it ends.
    pub fn pipe(pipe: File, rate: u32) -> std::io::Result<Self> {
        Ok(Self {
            source: Source::Pipe(Pipe::read(pipe, rate)?),
            rate,
            once: true,
        })
    }

    pub fn once(self) -> Self {
        Self { once: true, ..self }
    }

    /// Fills `out` from sample `at` on and moves it. False once the sound has
    /// ended, with silence after it.
    fn read(&self, at: &mut usize, out: &mut [i16]) -> bool {
        match &self.source {
            Source::Tone(pcm) if self.once => {
                let part = out.len().min(pcm.len() - *at);
                out[..part].copy_from_slice(&pcm[*at..*at + part]);
                out[part..].fill(0);
                *at += part;
                *at < pcm.len()
            }
            Source::Tone(pcm) => {
                for sample in out {
                    *sample = pcm[*at];
                    *at = (*at + 1) % pcm.len();
                }
                true
            }
            Source::File(tone) if self.once => tone.read_once(at, out),
            Source::File(tone) => {
                tone.read(at, out);
                true
            }
            Source::Pipe(pipe) => pipe.take(out),
        }
    }
}

/// A pipe's sound, read ahead by a thread: the audio thread never waits.
pub struct Pipe {
    state: Mutex<Piped>,
    taken: Condvar,
}

#[derive(Default)]
struct Piped {
    samples: VecDeque<i16>,
    ended: bool,
}

impl Pipe {
    fn read(mut from: File, rate: u32) -> std::io::Result<Arc<Self>> {
        let pipe = Arc::new(Self {
            state: Mutex::default(),
            taken: Condvar::new(),
        });
        let theirs = Arc::downgrade(&pipe);
        let most = (PIPED.as_secs_f32() * rate as f32) as usize * usize::from(CHANNELS);
        std::thread::Builder::new()
            .name("sound-pipe".into())
            .spawn(move || {
                // What is over from the last read: whole frames only.
                let (mut bytes, mut over) = ([0u8; 4096], 0);
                loop {
                    let read = match from.read(&mut bytes[over..]) {
                        Ok(read) => read,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => 0,
                    };
                    let Some(pipe) = theirs.upgrade() else {
                        return;
                    };
                    let mut state = lock_unpoisoned(&pipe.state);
                    if read == 0 {
                        state.ended = true;
                        return;
                    }
                    let whole = (over + read) / 4 * 4;
                    let samples = bytes[..whole].chunks_exact(2);
                    (state.samples).extend(samples.map(|x| i16::from_le_bytes([x[0], x[1]])));
                    while state.samples.len() > most {
                        // Woken now and then, to see that nobody plays it.
                        let (next, waited) = pipe
                            .taken
                            .wait_timeout(state, Duration::from_secs(1))
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state = next;
                        if waited.timed_out() && Arc::strong_count(&pipe) == 1 {
                            return;
                        }
                    }
                    drop(state);
                    bytes.copy_within(whole..over + read, 0);
                    over = over + read - whole;
                }
            })?;
        Ok(pipe)
    }

    fn take(&self, out: &mut [i16]) -> bool {
        let mut state = lock_unpoisoned(&self.state);
        let part = out.len().min(state.samples.len());
        for (out, sample) in out.iter_mut().zip(state.samples.drain(..part)) {
            *out = sample;
        }
        out[part..].fill(0);
        self.taken.notify_one();
        !state.ended || !state.samples.is_empty()
    }
}

/// What a sound's samples are multiplied by to be heard at `volume` on an
/// output at `level`: volumes are cubic, as every slider has them.
fn gain_for(volume: f64, level: f64) -> f32 {
    if volume <= 0.0 || level <= 0.0 {
        return 0.0;
    }
    (volume / level).powi(3) as f32
}

/// How loud a volume of PulseAudio lets anything be, 0 to 1.
fn level_of(volume: &[u32], muted: bool) -> f64 {
    if muted || volume.is_empty() {
        return 0.0;
    }
    let sum: u64 = volume.iter().map(|&value| u64::from(value)).sum();
    (sum as f64 / volume.len() as f64 / f64::from(PA_VOLUME_NORM)).clamp(0.0, 1.0)
}

impl Sink {
    fn level(&self) -> f64 {
        level_of(&self.volume, self.muted)
    }

    /// The least level at which a sound for `role` can be heard at `volume`.
    fn least(&self, role: Role, volume: f64) -> f64 {
        match (self.hardware, role.rings()) {
            (false, _) => FLOOR,
            (true, true) => volume,
            (true, false) => 0.0,
        }
    }

    fn is_as(&self, before: &Before) -> bool {
        let mut channels = self.volume.iter().zip(&before.volume);
        self.muted == before.muted && channels.all(|(now, then)| now.abs_diff(*then) <= 2)
    }
}

impl Before {
    fn level(&self) -> f64 {
        level_of(&self.volume, self.muted)
    }
}

/// Whether a leftover output at `now` is still as a sound left it, and not as
/// someone has set it since. It was at `before`.
fn left_raised(now: f64, before: f64, hardware: bool) -> bool {
    if hardware {
        return now > before + CLOSE;
    }
    // Versions until 2026-12-28 raised every output to 100%.
    (now - FLOOR).abs() < CLOSE || now > 1.0 - CLOSE
}

/// Puts an output back as it was `before`. False when it is away, or a call
/// takes it away meanwhile: the server says yes to a volume that is then lost.
/// One that has just come back gets the volume it left with once more, from
/// the session manager: a `leftover` is looked at after that.
fn put_sink_back(session: &PulseSession, name: &CStr, before: &Before, leftover: bool) -> bool {
    // Muted first and unmuted last: nothing is heard in between.
    let set = (!before.muted || session.mute_sink(name, true))
        && session.set_sink_volume(name, &before.volume)
        && (before.muted || session.mute_sink(name, false));
    if !set {
        return false;
    }
    if leftover {
        std::thread::sleep(NOTED);
    }
    let until = Instant::now() + NOTED;
    loop {
        match session.sink(name.to_owned()) {
            Some(sink) if sink.is_as(before) => return true,
            Some(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => return false,
        }
    }
}

/// Puts back every output that was raised and every stream that was muted.
/// Take the gate first, and be sure that nobody has the output. False when
/// an output could not be put back; it is still noted then.
fn put_back(session: &PulseSession, shared: &Shared, leftover: bool) -> bool {
    let (mut done, mut headphones) = (true, false);
    for name in shared.raised() {
        let Some(before) = shared.before(&name) else {
            shared.lowered(&name);
            continue;
        };
        let Some(sink) = session.sink(name.clone()) else {
            done = false;
            continue;
        };
        let changed = leftover && !left_raised(sink.level(), before.level(), sink.hardware);
        let as_it_was = changed || sink.is_as(&before);
        headphones |= sink.hardware && !as_it_was;
        if as_it_was || put_sink_back(session, &name, &before, leftover) {
            shared.lowered(&name);
        } else {
            done = false;
        }
    }
    if headphones {
        std::thread::sleep(LOWERED);
    }
    let gone: Vec<Muted> = (shared.take_muted().into_iter())
        .filter(|stream| !session.mute_stream(stream.index, false))
        .collect();
    for stream in &gone {
        forget_mute(session, stream);
    }
    done
}

/// The session manager remembers the mute of a stream that ended meanwhile,
/// and the program's next one would be silent. One that plays nothing, known
/// by the same properties, is unmuted in its place.
fn forget_mute(session: &PulseSession, stream: &Muted) {
    if stream.properties.is_empty() {
        return;
    }
    let silent = Stream::connect(
        session,
        &(stream.properties.iter())
            .filter_map(|(key, value)| {
                Some((
                    CString::new(key.as_str()).ok()?,
                    CString::new(value.as_str()).ok()?,
                ))
            })
            .collect::<Vec<_>>(),
        SAMPLE_RATE,
        None,
        None,
    );
    let Ok(silent) = silent else { return };
    // It gets the remembered mute first; unmuting it before changes nothing.
    std::thread::sleep(NOTED);
    session.mute_stream(silent.index, false);
    std::thread::sleep(NOTED);
    silent.disconnect(session);
}

/// Puts back what a program that died, or an output that was away, left
/// raised, unless something plays. False when an output still cannot be.
pub fn restore() -> bool {
    let Ok(shared) = Shared::open() else {
        return true;
    };
    let _gate = shared.gate();
    if shared.held() || (shared.raised().is_empty()) {
        return true;
    }
    let Ok(session) = PulseApi::load()
        .and_then(|api| PulseSession::connect(Arc::new(api), c"Denial").map_err(str::to_owned))
    else {
        return false;
    };
    put_back(&session, &shared, true)
}

/// Two samples in floating point.
const FRAME: usize = 8;

struct WriteState {
    api: Arc<PulseApi>,
    sound: Sound,
    /// The sample of `sound` that comes next.
    at: usize,
    /// Its samples before the gain.
    samples: Vec<i16>,
    gain: f32,
    /// The gain it moves to, and how far per frame.
    aim: f32,
    step: f32,
    /// How many frames a change takes.
    ramp: f32,
    target: Arc<AtomicU32>,
    /// Silence until then.
    begun: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

unsafe extern "C" fn on_stream_write(
    stream: *mut PaStream,
    requested: usize,
    userdata: *mut c_void,
) {
    if userdata.is_null() || requested == 0 {
        return;
    }
    // SAFETY: WriteState lives inside Player, which leaves it alone until the
    // stream is disconnected.
    let state = unsafe { &mut *userdata.cast::<WriteState>() };
    let mut remaining = requested;
    while remaining >= FRAME && !state.ended.load(Ordering::Relaxed) {
        let mut ptr: *mut c_void = ptr::null_mut();
        let mut nbytes = remaining;
        // SAFETY: stream is valid during its write callback.
        if unsafe { (state.api.stream_begin_write)(stream, &mut ptr, &mut nbytes) } < 0
            || ptr.is_null()
            || nbytes < FRAME
        {
            break;
        }
        let frames = nbytes / FRAME;
        let bytes = frames * FRAME;
        // SAFETY: libpulse provides a writable buffer of `nbytes` bytes aligned
        // for the stream's frames.
        let out = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<f32>(), frames * 2) };
        let target = f32::from_bits(state.target.load(Ordering::Acquire));
        if target != state.aim {
            state.aim = target;
            state.step = (target - state.gain).abs() / state.ramp;
        }
        state.samples.clear();
        state.samples.resize(out.len(), 0);
        let more = !state.begun.load(Ordering::Acquire)
            || state.sound.read(&mut state.at, &mut state.samples);
        for (out, samples) in out.chunks_exact_mut(2).zip(state.samples.chunks_exact(2)) {
            if state.gain < target {
                state.gain = (state.gain + state.step).min(target);
            } else if state.gain > target {
                state.gain = (state.gain - state.step).max(target);
            }
            for (out, sample) in out.iter_mut().zip(samples) {
                *out = f32::from(*sample) / 32_768.0 * state.gain;
            }
        }
        // SAFETY: ptr came from pa_stream_begin_write; passing free_cb = None
        // hands ownership back to libpulse.
        if unsafe { (state.api.stream_write)(stream, ptr, bytes, None, 0, PA_SEEK_RELATIVE) } < 0 {
            break;
        }
        if !more {
            state.ended.store(true, Ordering::Release);
        }
        remaining = remaining.saturating_sub(bytes);
    }
}

/// A stream of the server, corked until it plays.
struct Stream {
    stream: *mut PaStream,
    index: u32,
    _signal: Box<SignalCtx>,
}

impl Stream {
    /// On the output `sink`, which it never leaves, or on the one in use. What
    /// `write` is must stay where it is, untouched, until [`Self::disconnect`].
    fn connect(
        session: &PulseSession,
        properties: &[(CString, CString)],
        rate: u32,
        sink: Option<&CStr>,
        write: Option<*mut WriteState>,
    ) -> Result<Self, &'static str> {
        let api = &session.api;
        let mut signal = Box::new(SignalCtx {
            mainloop: session.mainloop,
            signal: api.mainloop_signal,
        });
        let spec = PaSampleSpec {
            format: PA_SAMPLE_FLOAT32LE,
            rate,
            channels: CHANNELS,
        };
        // About 50 ms, so that changes of the volume and the end are heard soon.
        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: rate / 20 * FRAME as u32,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        let name = (properties.iter())
            .find(|(key, _)| key.as_c_str() == c"media.name")
            .map_or(c"Sound", |(_, name)| name);
        // SAFETY: every call is made under the mainloop's lock, and what the
        // callbacks point to outlives the stream.
        unsafe {
            let mut full = PaCVolume::default();
            (api.cvolume_set)(&mut full, u32::from(CHANNELS), PA_VOLUME_NORM);
            (api.mainloop_lock)(session.mainloop);
            let _unlock = Unlock(session);
            let props = (api.proplist_new)();
            if props.is_null() {
                return Err("could not allocate a stream's properties");
            }
            for (key, value) in properties {
                (api.proplist_sets)(props, key.as_ptr(), value.as_ptr());
            }
            let stream = (api.stream_new_with_proplist)(
                session.context,
                name.as_ptr(),
                &spec,
                ptr::null(),
                props,
            );
            (api.proplist_free)(props);
            if stream.is_null() {
                return Err("could not create a PulseAudio stream");
            }
            (api.stream_set_state_callback)(
                stream,
                Some(on_stream_state),
                (&mut *signal as *mut SignalCtx).cast(),
            );
            if let Some(write) = write {
                (api.stream_set_write_callback)(stream, Some(on_stream_write), write.cast());
            }
            let connected = (api.stream_connect_playback)(
                stream,
                sink.map_or(ptr::null(), CStr::as_ptr),
                &attr,
                PA_STREAM_START_CORKED
                    | PA_STREAM_INTERPOLATE_TIMING
                    | PA_STREAM_AUTO_TIMING_UPDATE
                    | if sink.is_some() {
                        PA_STREAM_DONT_MOVE
                    } else {
                        0
                    },
                &full,
                ptr::null_mut(),
            ) >= 0;
            while connected
                && stream_state_is_good((api.stream_get_state)(stream))
                && (api.stream_get_state)(stream) != PA_STREAM_READY
                && context_state_is_good((api.context_get_state)(session.context))
            {
                (api.mainloop_wait)(session.mainloop);
            }
            let ready = connected && (api.stream_get_state)(stream) == PA_STREAM_READY;
            if !ready {
                release(session, stream);
                return Err("a PulseAudio stream did not become ready");
            }
            Ok(Self {
                stream,
                index: (api.stream_get_index)(stream),
                _signal: signal,
            })
        }
    }

    /// Whether the server still has it: it goes with its output.
    fn lives(&self, session: &PulseSession) -> bool {
        // SAFETY: the stream is one of `session`, whose mainloop is locked.
        unsafe {
            (session.api.mainloop_lock)(session.mainloop);
            let _unlock = Unlock(session);
            stream_state_is_good((session.api.stream_get_state)(self.stream))
        }
    }

    fn disconnect(self, session: &PulseSession) {
        // SAFETY: the lock keeps the callbacks from running; they are cleared
        // before what they point to goes.
        unsafe {
            (session.api.mainloop_lock)(session.mainloop);
            let _unlock = Unlock(session);
            release(session, self.stream);
        }
    }
}

/// Unlocks a session's mainloop when it goes.
struct Unlock<'a>(&'a PulseSession);

impl Drop for Unlock<'_> {
    fn drop(&mut self) {
        // SAFETY: whoever made it has the lock.
        unsafe { (self.0.api.mainloop_unlock)(self.0.mainloop) };
    }
}

/// # Safety
///
/// `stream` is one of `session`, whose mainloop is locked, and is not used
/// afterwards.
unsafe fn release(session: &PulseSession, stream: *mut PaStream) {
    let api = &session.api;
    unsafe {
        (api.stream_set_state_callback)(stream, None, ptr::null_mut());
        (api.stream_set_write_callback)(stream, None, ptr::null_mut());
        (api.stream_disconnect)(stream);
        (api.stream_unref)(stream);
    }
}

/// Mutes the streams of others, those that begin later too.
struct Muting {
    api: Arc<PulseApi>,
    shared: Shared,
    active: AtomicBool,
    /// Whether it muted anything.
    any: AtomicBool,
}

impl Muting {
    /// Mutes the stream `info` is of, unless it is silent already or one that
    /// must be heard.
    ///
    /// # Safety
    ///
    /// Called from a callback of `context` that has `info`.
    unsafe fn consider(&self, context: *mut PaContext, info: &PaSinkInputInfoPrefix) {
        if info.mute != 0 || info.proplist.is_null() || !self.active.load(Ordering::Acquire) {
            return;
        }
        let property = |key: &CStr| {
            // SAFETY: the list and its strings live as long as the callback.
            unsafe {
                let value = (self.api.proplist_gets)(info.proplist, key.as_ptr());
                (!value.is_null()).then(|| CStr::from_ptr(value).to_string_lossy().into_owned())
            }
        };
        let rings = property(c"media.role").is_some_and(|role| {
            let mut roles = Role::ALL.into_iter();
            roles.any(|ours| role.eq_ignore_ascii_case(ours.name()))
        });
        if rings {
            return;
        }
        let properties: BTreeMap<String, String> = (KNOWN_BY.into_iter())
            .filter_map(|key| Some((key.to_string_lossy().into_owned(), property(key)?)))
            .collect();
        let stream = Muted {
            index: info.index,
            properties,
        };
        // Noted first: one that nobody would unmute stays as it is.
        if self.shared.mute(&stream).is_err() {
            return;
        }
        self.any.store(true, Ordering::Release);
        // SAFETY: the context is valid in its callback; nobody waits for the
        // operation, which the server does in the order it was told.
        unsafe {
            let op = (self.api.context_set_sink_input_mute)(
                context,
                info.index,
                1,
                None,
                ptr::null_mut(),
            );
            if !op.is_null() {
                (self.api.operation_unref)(op);
            }
        }
    }
}

struct Listing<'a> {
    muting: &'a Muting,
    done: bool,
}

unsafe extern "C" fn on_stream_list(
    context: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live until run_op finishes.
    let query = unsafe { &*userdata.cast::<Query<Listing>>() };
    if eol == 0 && !info.is_null() {
        // SAFETY: libpulse owns info for callback life.
        unsafe { (lock_unpoisoned(&query.state).muting).consider(context, &*info) };
        return;
    }
    lock_unpoisoned(&query.state).done = true;
    // SAFETY: mainloop is live during callback.
    unsafe { query.signal() };
}

unsafe extern "C" fn on_new_stream(
    context: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() || eol != 0 || info.is_null() {
        return;
    }
    // SAFETY: Muting outlives the context; libpulse owns info for callback life.
    unsafe { (*userdata.cast::<Muting>()).consider(context, &*info) };
}

unsafe extern "C" fn on_subscription(
    context: *mut PaContext,
    event: u32,
    index: u32,
    userdata: *mut c_void,
) {
    if userdata.is_null()
        || event & PA_SUBSCRIPTION_EVENT_FACILITY_MASK != PA_SUBSCRIPTION_EVENT_SINK_INPUT
        || event & PA_SUBSCRIPTION_EVENT_TYPE_MASK != PA_SUBSCRIPTION_EVENT_NEW
    {
        return;
    }
    // SAFETY: Muting outlives the context, which is valid in its callback.
    unsafe {
        let muting = &*userdata.cast::<Muting>();
        let op =
            (muting.api.context_get_sink_input_info)(context, index, Some(on_new_stream), userdata);
        if !op.is_null() {
            (muting.api.operation_unref)(op);
        }
    }
}

/// A sound playing.
pub struct Player {
    session: PulseSession,
    /// None while its output is away.
    stream: Option<Stream>,
    /// The output the stream is on.
    sink: Option<CString>,
    /// What the stream plays.
    write: Box<WriteState>,
    muting: Box<Muting>,
    /// While it has the output.
    held: Option<File>,
    role: Role,
    target: Arc<AtomicU32>,
    ended: Arc<AtomicBool>,
}

impl Player {
    /// Starts `sound` at `volume`, 0 to 1.
    pub fn start(sound: Sound, role: Role, volume: f64) -> Result<Self, String> {
        let shared = Shared::open().map_err(|error| error.to_string())?;
        let api = Arc::new(PulseApi::load()?);
        let session = PulseSession::connect(Arc::clone(&api), role.program())?;
        let target = Arc::new(AtomicU32::new(0f32.to_bits()));
        let begun = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let write = Box::new(WriteState {
            api: Arc::clone(&api),
            ramp: sound.rate as f32 * RAMP.as_secs_f32(),
            sound,
            at: 0,
            samples: Vec::new(),
            gain: 0.0,
            aim: 0.0,
            step: 0.0,
            target: Arc::clone(&target),
            begun: Arc::clone(&begun),
            ended: Arc::clone(&ended),
        });
        let sink = session.default_sink().map(|sink| sink.name);
        let mut player = Self {
            muting: Box::new(Muting {
                api,
                shared,
                active: AtomicBool::new(false),
                any: AtomicBool::new(false),
            }),
            session,
            stream: None,
            sink: None,
            write,
            held: None,
            role,
            target,
            ended,
        };
        player.play_on(sink)?;
        player.begin(volume);
        if player.muting.any.load(Ordering::Acquire) {
            std::thread::sleep(MUTED);
        }
        player.set_volume(volume);
        begun.store(true, Ordering::Release);
        Ok(player)
    }

    /// Plays on `sink` from now on, silent until its gain for that is set. A
    /// stream never moves by itself: samples made louder for one output would
    /// be far too loud on another.
    fn play_on(&mut self, sink: Option<CString>) -> Result<(), &'static str> {
        self.target.store(0f32.to_bits(), Ordering::Release);
        if let Some(stream) = self.stream.take() {
            stream.disconnect(&self.session);
        }
        (self.write.gain, self.write.aim) = (0.0, 0.0);
        let property = |key: &CStr, value: &CStr| (key.to_owned(), value.to_owned());
        let name = CString::new(self.role.name()).unwrap_or_default();
        let properties = [
            property(c"media.role", &name),
            property(c"media.name", self.role.program()),
            property(c"application.name", self.role.program()),
            // Its stream is at 100%, whatever another one like it was at.
            property(c"state.restore-props", c"false"),
        ];
        let stream = Stream::connect(
            &self.session,
            &properties,
            self.write.sound.rate,
            sink.as_deref(),
            Some(&mut *self.write),
        )?;
        self.session.cork(stream.stream, false);
        self.stream = Some(stream);
        self.sink = sink;
        Ok(())
    }

    /// Takes the output if this sound needs it.
    fn begin(&mut self, volume: f64) {
        let shared = &self.muting.shared;
        let gate = shared.gate();
        let taken = shared.held();
        if !taken {
            put_back(&self.session, shared, true);
        }
        let Some(sink) = self.session.default_sink() else {
            return;
        };
        // One that another sound raised must stay so until this one ends too.
        let raised = taken && shared.before(&sink.name).is_some();
        if self.role.rings() || raised || volume > sink.level() {
            self.hold(&gate);
        }
        if self.role.rings() && self.held.is_some() {
            self.mute_the_rest();
        }
    }

    /// Has the output from now on.
    fn hold(&mut self, _gate: &Option<File>) {
        match self.muting.shared.hold() {
            Ok(held) => self.held = Some(held),
            Err(error) => eprintln!("denial-sounds: could not take the output: {error}"),
        }
    }

    fn mute_the_rest(&self) {
        self.muting.active.store(true, Ordering::Release);
        let (api, muting) = (&self.session.api, &*self.muting);
        // SAFETY: Muting lives until the session is closed.
        unsafe {
            (api.mainloop_lock)(self.session.mainloop);
            let _unlock = Unlock(&self.session);
            (api.context_set_subscribe_callback)(
                self.session.context,
                Some(on_subscription),
                ptr::from_ref(muting).cast_mut().cast(),
            );
        }
        self.session.apply_op(|ctx, cb, data| unsafe {
            (api.context_subscribe)(ctx, PA_SUBSCRIPTION_MASK_SINK_INPUT, cb, data)
        });
        let query = Query::new(
            api,
            self.session.mainloop,
            Listing {
                muting,
                done: false,
            },
        );
        self.session.run_op(
            &query,
            |listing| listing.done,
            |ctx, data| unsafe {
                (api.context_get_sink_input_info_list)(ctx, Some(on_stream_list), data)
            },
        );
    }

    /// Changes the volume, 0 to 1, of the sound playing. Also follows the
    /// output: call it every [`FOLLOW`] with the same volume.
    pub fn set_volume(&mut self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        let Some(sink) = self.session.default_sink() else {
            return;
        };
        let there = self.sink.as_ref() == Some(&sink.name)
            && (self.stream.as_ref()).is_some_and(|stream| stream.lives(&self.session));
        // An output that is just coming or going: again next time.
        if !there && self.play_on(Some(sink.name.clone())).is_err() {
            return;
        }
        let gain = self.gain_on(&sink, volume);
        self.target.store(gain.to_bits(), Ordering::Release);
    }

    /// The gain with which this is heard at `volume` on `sink`, which lets it
    /// through from now on.
    fn gain_on(&self, sink: &Sink, volume: f64) -> f32 {
        let level = sink.level();
        if volume <= level {
            return gain_for(volume, level);
        }
        let ready = self.held.as_ref().and_then(|_| self.ready(sink, volume));
        match ready {
            Some(level) if !sink.hardware => gain_for(volume, level),
            Some(level) => gain_for(volume, level).min(1.0),
            None => gain_for(volume, level).min(1.0),
        }
    }

    /// Readies `sink`, which is quieter than `volume`, and returns its level.
    /// It is noted even when it can stay as it is: Denial changes the media
    /// volume in the note then, and not under samples made louder for it.
    fn ready(&self, sink: &Sink, volume: f64) -> Option<f64> {
        let shared = &self.muting.shared;
        let _gate = shared.gate();
        let before = Before {
            volume: sink.volume.clone(),
            muted: sink.muted,
        };
        if let Err(error) = shared.raise(&sink.name, &before) {
            eprintln!("denial-sounds: the output stays as it is: {error}");
            return None;
        }
        let least = (sink.least(self.role, volume) * f64::from(PA_VOLUME_NORM)).round() as u32;
        let least_level = f64::from(least) / f64::from(PA_VOLUME_NORM);
        if sink.level() >= least_level {
            return Some(sink.level());
        }
        // Unmuted last: it may have been muted at any volume.
        let set = self
            .session
            .set_sink_volume(&sink.name, &vec![least; sink.volume.len()])
            && (!sink.muted || self.session.mute_sink(&sink.name, false));
        set.then_some(least_level)
    }

    /// Whether all of the sound was handed over; it is still heard.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// Ends the sound and puts back what was changed for it. False when an
    /// output could not be put back, as when a call took it away: try
    /// [`restore`] later.
    pub fn stop(mut self) -> bool {
        self.end()
    }

    fn end(&mut self) -> bool {
        if let Some(stream) = self.stream.take() {
            if self.ended() {
                self.session.drain(stream.stream);
            } else {
                self.target.store(0f32.to_bits(), Ordering::Release);
                std::thread::sleep(RAMP + Duration::from_millis(10));
            }
            self.session.cork(stream.stream, true);
            self.session.flush(stream.stream);
            stream.disconnect(&self.session);
        }

        let mut done = true;
        if let Some(held) = self.held.take() {
            let shared = &self.muting.shared;
            let _gate = shared.gate();
            // SAFETY: the lock keeps the callback from running.
            unsafe {
                let api = &self.session.api;
                (api.mainloop_lock)(self.session.mainloop);
                let _unlock = Unlock(&self.session);
                self.muting.active.store(false, Ordering::Release);
                (api.context_set_subscribe_callback)(self.session.context, None, ptr::null_mut());
            }
            drop(held);
            if !shared.held() {
                done = put_back(&self.session, shared, false);
            }
        }
        self.session.close();
        done
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(volume: &[u32], muted: bool, hardware: bool) -> Sink {
        Sink {
            name: c"speaker".to_owned(),
            volume: volume.to_vec(),
            muted,
            hardware,
        }
    }

    #[test]
    fn a_sound_is_as_loud_as_its_own_volume() {
        assert_eq!(gain_for(0.0, 0.5), 0.0);
        assert_eq!(gain_for(0.5, 0.0), 0.0);
        // Heard at 40% whatever the media volume is.
        for level in [FLOOR, 0.2, 0.8, 1.0] {
            let heard = level.powi(3) as f32 * gain_for(0.4, level);
            assert!((heard - 0.4_f32.powi(3)).abs() < 1e-5, "{heard} at {level}");
        }
    }

    #[test]
    fn only_headphones_are_raised_and_as_far_as_a_call_needs() {
        let (speaker, headphones) = (sink(&[0], false, false), sink(&[0], false, true));
        for role in Role::ALL {
            assert_eq!(speaker.least(role, 1.0), FLOOR);
        }
        assert_eq!(headphones.least(Role::Ringtone, 0.4), 0.4);
        assert_eq!(headphones.least(Role::Notification, 0.4), 0.0);
        // What is left if it is never put back: a 24 bit output's last bits.
        assert!(gain_for(FLOOR, 1.0) < 1.1e-6);
    }

    #[test]
    fn a_leftover_is_put_back_unless_someone_has_set_it() {
        assert!(left_raised(FLOOR, 0.0, false));
        assert!(left_raised(1.0, 0.0, false));
        assert!(!left_raised(0.0, 0.0, false));
        assert!(!left_raised(0.5, 0.0, false));
        assert!(left_raised(0.4, 0.1, true));
        assert!(!left_raised(0.1, 0.1, true));
    }

    #[test]
    fn a_muted_output_lets_nothing_be_heard() {
        assert_eq!(sink(&[32_768, 32_768], false, false).level(), 0.5);
        assert_eq!(sink(&[65_536], true, false).level(), 0.0);
        assert_eq!(sink(&[], false, false).level(), 0.0);
        // Outputs round their volume.
        let before = |volume, muted| Before {
            volume: vec![volume],
            muted,
        };
        assert!(sink(&[32_767], false, false).is_as(&before(32_768, false)));
        assert!(!sink(&[32_768], true, false).is_as(&before(32_768, false)));
        assert!(!sink(&[655], false, false).is_as(&before(0, false)));
    }

    #[test]
    fn a_tone_goes_around_or_ends() {
        let tone = || Sound::tone(Arc::new([1, 2, 3, 4]));
        let (mut at, mut out) = (2, [0; 6]);
        assert!(tone().read(&mut at, &mut out));
        assert_eq!((out, at), ([3, 4, 1, 2, 3, 4], 0));
        let once = tone().once();
        let (mut at, mut out) = (0, [9; 2]);
        assert!(once.read(&mut at, &mut out));
        let mut out = [9; 4];
        assert!(!once.read(&mut at, &mut out));
        assert_eq!(out, [3, 4, 0, 0]);
    }

    #[test]
    fn a_pipe_is_played_to_its_end() {
        let path = std::env::temp_dir().join(format!("denial-sounds-pipe-{}", std::process::id()));
        // Longer than what waits, and an odd byte that is no sample.
        let samples: Vec<i16> = (0..60_000).map(|x| x as i16).collect();
        let mut bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        bytes.push(1);
        std::fs::write(&path, bytes).unwrap();
        let sound = Sound::pipe(File::open(&path).unwrap(), SAMPLE_RATE).unwrap();
        std::fs::remove_file(&path).unwrap();
        let Source::Pipe(pipe) = &sound.source else {
            unreachable!()
        };
        let mut heard = Vec::new();
        loop {
            // Silence is for the player; here only what there is counts.
            let waiting = lock_unpoisoned(&pipe.state).samples.len().min(512);
            let mut out = vec![0; waiting];
            let more = sound.read(&mut 0, &mut out);
            heard.extend(out);
            if !more {
                break;
            }
            std::thread::yield_now();
        }
        assert!(heard == samples);
    }
}
