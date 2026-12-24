//! Ringtone audio playback through PulseAudio / PipeWire (`libpulse.so.0`).
//!
//! Opens a connection only while a call rings and closes it as soon as ringing
//! stops, so nothing stale survives an audio server restart. While ringing:
//!
//! - The ringtone, built in or a file's, plays on a `media.role=ringtone`
//!   stream from a circular PCM buffer with smooth gain ramping, so looping is
//!   gapless and live ring volume changes have no clicks or stutters.
//! - Other playing streams are temporarily muted so media does not talk over
//!   or blast alongside the ringtone.
//! - If the default output is muted or quieter than the ring volume, it is
//!   temporarily unmuted and raised to 100%, then restored to its exact prior
//!   volume and mute state once ringing stops (while the ringtone stream is
//!   still corked, so Denial ignores the transient sink jump).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tone_decoder::Tone;

use crate::ringtone::{CHANNELS, Ringtone, SAMPLE_RATE};

const PA_SAMPLE_S16LE: c_int = 3;
const PA_VOLUME_NORM: u32 = 65_536;
const PA_CONTEXT_READY: c_int = 4;
const PA_STREAM_READY: c_int = 2;
const PA_OPERATION_RUNNING: c_int = 0;
const PA_STREAM_START_CORKED: u32 = 1;
const PA_STREAM_INTERPOLATE_TIMING: u32 = 2;
const PA_STREAM_AUTO_TIMING_UPDATE: u32 = 8;
const PA_SEEK_RELATIVE: c_int = 0;
const PA_SUBSCRIPTION_MASK_SINK_INPUT: u32 = 1 << 2;
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x0f;
const PA_SUBSCRIPTION_EVENT_TYPE_MASK: u32 = 0x30;
const PA_SUBSCRIPTION_EVENT_NEW: u32 = 0x00;
const PA_SUBSCRIPTION_EVENT_SINK_INPUT: u32 = 2;
const PA_INVALID_INDEX: u32 = u32::MAX;

/// Gain ramp duration for smooth start, stop and live volume transitions.
const RAMP_SECS: f32 = 0.015;

/// What a ringing call sounds like: a loop of interleaved stereo.
pub enum Sound {
    BuiltIn(Arc<Ringtone>),
    /// A file's tone that is ready, and its sample rate.
    File(Tone, u32),
}

impl Sound {
    fn rate(&self) -> u32 {
        match self {
            Self::BuiltIn(_) => SAMPLE_RATE,
            Self::File(_, rate) => *rate,
        }
    }

    /// Fills `out` from sample `at` on and moves it, around at the end.
    fn read(&self, at: &mut usize, out: &mut [i16]) {
        match self {
            Self::BuiltIn(tone) => {
                for sample in out {
                    *sample = tone.pcm[*at];
                    *at = (*at + 1) % tone.pcm.len();
                }
            }
            Self::File(tone, _) => tone.read(at, out),
        }
    }
}

#[repr(C)]
struct PaThreadedMainloop {
    _private: [u8; 0],
}

#[repr(C)]
struct PaMainloopApi {
    _private: [u8; 0],
}

#[repr(C)]
struct PaContext {
    _private: [u8; 0],
}

#[repr(C)]
struct PaStream {
    _private: [u8; 0],
}

#[repr(C)]
struct PaOperation {
    _private: [u8; 0],
}

#[repr(C)]
struct PaProplist {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaCVolume {
    channels: u8,
    values: [u32; 32],
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

#[repr(C)]
struct PaServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: PaSampleSpec,
    default_sink_name: *const c_char,
    default_source_name: *const c_char,
    cookie: u32,
    channel_map: PaChannelMap,
}

#[repr(C)]
struct PaSinkInfoPrefix {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    owner_module: u32,
    volume: PaCVolume,
    mute: c_int,
}

#[repr(C)]
struct PaSinkInputInfoPrefix {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    sink: u32,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    volume: PaCVolume,
    buffer_usec: u64,
    sink_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    mute: c_int,
    proplist: *mut PaProplist,
    corked: c_int,
}

type ContextStateCb = Option<unsafe extern "C" fn(*mut PaContext, *mut c_void)>;
type StreamStateCb = Option<unsafe extern "C" fn(*mut PaStream, *mut c_void)>;
type StreamWriteCb = Option<unsafe extern "C" fn(*mut PaStream, usize, *mut c_void)>;
type StreamSuccessCb = Option<unsafe extern "C" fn(*mut PaStream, c_int, *mut c_void)>;
type ServerInfoCb = Option<unsafe extern "C" fn(*mut PaContext, *const PaServerInfo, *mut c_void)>;
type SinkInfoCb =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInfoPrefix, c_int, *mut c_void)>;
type SinkInputInfoCb =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInputInfoPrefix, c_int, *mut c_void)>;
type SuccessCb = Option<unsafe extern "C" fn(*mut PaContext, c_int, *mut c_void)>;
type SubscriptionCb = Option<unsafe extern "C" fn(*mut PaContext, u32, u32, *mut c_void)>;
type FreeCb = Option<unsafe extern "C" fn(*mut c_void)>;

struct PulseApi {
    handle: *mut c_void,
    mainloop_new: unsafe extern "C" fn() -> *mut PaThreadedMainloop,
    mainloop_free: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_start: unsafe extern "C" fn(*mut PaThreadedMainloop) -> c_int,
    mainloop_stop: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_lock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_unlock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_wait: unsafe extern "C" fn(*mut PaThreadedMainloop),
    mainloop_signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    mainloop_get_api: unsafe extern "C" fn(*mut PaThreadedMainloop) -> *mut PaMainloopApi,
    proplist_new: unsafe extern "C" fn() -> *mut PaProplist,
    proplist_free: unsafe extern "C" fn(*mut PaProplist),
    proplist_sets: unsafe extern "C" fn(*mut PaProplist, *const c_char, *const c_char) -> c_int,
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    context_new_with_proplist: unsafe extern "C" fn(
        *mut PaMainloopApi,
        *const c_char,
        *const PaProplist,
    ) -> *mut PaContext,
    context_unref: unsafe extern "C" fn(*mut PaContext),
    context_connect:
        unsafe extern "C" fn(*mut PaContext, *const c_char, u32, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    context_set_state_callback: unsafe extern "C" fn(*mut PaContext, ContextStateCb, *mut c_void),
    context_set_subscribe_callback:
        unsafe extern "C" fn(*mut PaContext, SubscriptionCb, *mut c_void),
    context_subscribe:
        unsafe extern "C" fn(*mut PaContext, u32, SuccessCb, *mut c_void) -> *mut PaOperation,
    context_get_server_info:
        unsafe extern "C" fn(*mut PaContext, ServerInfoCb, *mut c_void) -> *mut PaOperation,
    context_get_sink_info_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        SinkInfoCb,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_volume_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaCVolume,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    context_set_sink_mute_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        c_int,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    context_get_sink_input_info_list:
        unsafe extern "C" fn(*mut PaContext, SinkInputInfoCb, *mut c_void) -> *mut PaOperation,
    context_get_sink_input_info:
        unsafe extern "C" fn(*mut PaContext, u32, SinkInputInfoCb, *mut c_void) -> *mut PaOperation,
    context_set_sink_input_mute: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        c_int,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    stream_new_with_proplist: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaSampleSpec,
        *const PaChannelMap,
        *mut PaProplist,
    ) -> *mut PaStream,
    stream_unref: unsafe extern "C" fn(*mut PaStream),
    stream_set_state_callback: unsafe extern "C" fn(*mut PaStream, StreamStateCb, *mut c_void),
    stream_set_write_callback: unsafe extern "C" fn(*mut PaStream, StreamWriteCb, *mut c_void),
    stream_connect_playback: unsafe extern "C" fn(
        *mut PaStream,
        *const c_char,
        *const PaBufferAttr,
        u32,
        *const PaCVolume,
        *mut PaStream,
    ) -> c_int,
    stream_disconnect: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_get_state: unsafe extern "C" fn(*const PaStream) -> c_int,
    stream_get_index: unsafe extern "C" fn(*const PaStream) -> u32,
    stream_cork: unsafe extern "C" fn(
        *mut PaStream,
        c_int,
        StreamSuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    stream_flush:
        unsafe extern "C" fn(*mut PaStream, StreamSuccessCb, *mut c_void) -> *mut PaOperation,
    stream_begin_write: unsafe extern "C" fn(*mut PaStream, *mut *mut c_void, *mut usize) -> c_int,
    stream_write:
        unsafe extern "C" fn(*mut PaStream, *const c_void, usize, FreeCb, i64, c_int) -> c_int,
    operation_cancel: unsafe extern "C" fn(*mut PaOperation),
    operation_get_state: unsafe extern "C" fn(*const PaOperation) -> c_int,
    operation_unref: unsafe extern "C" fn(*mut PaOperation),
    cvolume_avg: unsafe extern "C" fn(*const PaCVolume) -> u32,
    cvolume_set: unsafe extern "C" fn(*mut PaCVolume, u32, u32) -> *mut PaCVolume,
}

// SAFETY: libpulse symbols are process-global function pointers and `handle`
// is only closed on Drop after every PulseAudio context using it has ended.
unsafe impl Send for PulseApi {}
unsafe impl Sync for PulseApi {}

impl Drop for PulseApi {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle came from dlopen and outlives all Pulse handles.
            unsafe { libc::dlclose(self.handle) };
        }
    }
}

impl PulseApi {
    fn load() -> Result<Self, String> {
        // SAFETY: libpulse.so.0 is opened with RTLD_NOW | RTLD_LOCAL and every
        // symbol pointer is resolved from that handle before use.
        unsafe {
            let handle = libc::dlopen(c"libpulse.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return Err("could not load libpulse.so.0".into());
            }
            macro_rules! sym {
                ($name:literal) => {{
                    let ptr = libc::dlsym(handle, concat!($name, "\0").as_ptr().cast());
                    if ptr.is_null() {
                        libc::dlclose(handle);
                        return Err(format!("missing libpulse symbol {}", $name));
                    }
                    std::mem::transmute_copy(&ptr)
                }};
            }
            Ok(Self {
                handle,
                mainloop_new: sym!("pa_threaded_mainloop_new"),
                mainloop_free: sym!("pa_threaded_mainloop_free"),
                mainloop_start: sym!("pa_threaded_mainloop_start"),
                mainloop_stop: sym!("pa_threaded_mainloop_stop"),
                mainloop_lock: sym!("pa_threaded_mainloop_lock"),
                mainloop_unlock: sym!("pa_threaded_mainloop_unlock"),
                mainloop_wait: sym!("pa_threaded_mainloop_wait"),
                mainloop_signal: sym!("pa_threaded_mainloop_signal"),
                mainloop_get_api: sym!("pa_threaded_mainloop_get_api"),
                proplist_new: sym!("pa_proplist_new"),
                proplist_free: sym!("pa_proplist_free"),
                proplist_sets: sym!("pa_proplist_sets"),
                proplist_gets: sym!("pa_proplist_gets"),
                context_new_with_proplist: sym!("pa_context_new_with_proplist"),
                context_unref: sym!("pa_context_unref"),
                context_connect: sym!("pa_context_connect"),
                context_disconnect: sym!("pa_context_disconnect"),
                context_get_state: sym!("pa_context_get_state"),
                context_set_state_callback: sym!("pa_context_set_state_callback"),
                context_set_subscribe_callback: sym!("pa_context_set_subscribe_callback"),
                context_subscribe: sym!("pa_context_subscribe"),
                context_get_server_info: sym!("pa_context_get_server_info"),
                context_get_sink_info_by_name: sym!("pa_context_get_sink_info_by_name"),
                context_set_sink_volume_by_name: sym!("pa_context_set_sink_volume_by_name"),
                context_set_sink_mute_by_name: sym!("pa_context_set_sink_mute_by_name"),
                context_get_sink_input_info_list: sym!("pa_context_get_sink_input_info_list"),
                context_get_sink_input_info: sym!("pa_context_get_sink_input_info"),
                context_set_sink_input_mute: sym!("pa_context_set_sink_input_mute"),
                stream_new_with_proplist: sym!("pa_stream_new_with_proplist"),
                stream_unref: sym!("pa_stream_unref"),
                stream_set_state_callback: sym!("pa_stream_set_state_callback"),
                stream_set_write_callback: sym!("pa_stream_set_write_callback"),
                stream_connect_playback: sym!("pa_stream_connect_playback"),
                stream_disconnect: sym!("pa_stream_disconnect"),
                stream_get_state: sym!("pa_stream_get_state"),
                stream_get_index: sym!("pa_stream_get_index"),
                stream_cork: sym!("pa_stream_cork"),
                stream_flush: sym!("pa_stream_flush"),
                stream_begin_write: sym!("pa_stream_begin_write"),
                stream_write: sym!("pa_stream_write"),
                operation_cancel: sym!("pa_operation_cancel"),
                operation_get_state: sym!("pa_operation_get_state"),
                operation_unref: sym!("pa_operation_unref"),
                cvolume_avg: sym!("pa_cvolume_avg"),
                cvolume_set: sym!("pa_cvolume_set"),
            })
        }
    }
}

/// The default output's prior volume and mute state, kept so ringing never
/// leaves Media volume changed even if `callaudio` switched profiles first.
#[derive(Clone)]
pub struct SavedSink {
    name: CString,
    volume: PaCVolume,
    muted: bool,
    level: f64,
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn context_state_is_good(state: c_int) -> bool {
    (0..=PA_CONTEXT_READY).contains(&state)
}

fn stream_state_is_good(state: c_int) -> bool {
    (0..=PA_STREAM_READY).contains(&state)
}

/// Computes the linear PCM scale factor so the perceived loudness heard by
/// the user matches `ring_volume` on PipeWire/PulseAudio's cubic curve.
pub(crate) fn pcm_gain_for(ring_volume: f64, sink_level: f64, boosted: bool) -> f32 {
    let ring = ring_volume.clamp(0.0, 1.0);
    if ring <= 0.0 {
        return 0.0;
    }
    if boosted {
        (ring * ring * ring) as f32
    } else if sink_level > 0.0 {
        let ratio = (ring / sink_level).clamp(0.0, 1.0);
        (ratio * ratio * ratio) as f32
    } else {
        0.0
    }
}

/// Whether the output must be unmuted and raised to 100% to play at
/// `ring_volume`.
pub(crate) fn needs_sink_boost(ring_volume: f64, saved_level: f64, saved_muted: bool) -> bool {
    ring_volume > 0.0 && (saved_muted || saved_level + 1e-4 < ring_volume)
}

struct SignalCtx {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
}

unsafe extern "C" fn on_context_state(_ctx: *mut PaContext, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: SignalCtx lives until the context callback is cleared and mainloop stopped.
    unsafe {
        let ctx = &*userdata.cast::<SignalCtx>();
        (ctx.signal)(ctx.mainloop, 0);
    }
}

unsafe extern "C" fn on_stream_state(_stream: *mut PaStream, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: SignalCtx lives until the stream callback is cleared and mainloop stopped.
    unsafe {
        let ctx = &*userdata.cast::<SignalCtx>();
        (ctx.signal)(ctx.mainloop, 0);
    }
}

struct WriteState {
    api: Arc<PulseApi>,
    sound: Sound,
    /// The sample of `sound` that comes next.
    cursor: usize,
    current_gain: f32,
    /// How far the gain moves per frame while it changes.
    ramp_step: f32,
    target_gain: Arc<AtomicU32>,
}

unsafe extern "C" fn on_stream_write(
    stream: *mut PaStream,
    requested: usize,
    userdata: *mut c_void,
) {
    if userdata.is_null() || requested == 0 {
        return;
    }
    // SAFETY: WriteState lives inside Ringer until the stream is disconnected
    // and the threaded mainloop is stopped.
    let state = unsafe { &mut *userdata.cast::<WriteState>() };
    let mut remaining = requested;
    while remaining >= 4 {
        let mut ptr: *mut c_void = ptr::null_mut();
        let mut nbytes = remaining;
        // SAFETY: stream is valid during its write callback.
        if unsafe { (state.api.stream_begin_write)(stream, &mut ptr, &mut nbytes) } < 0
            || ptr.is_null()
            || nbytes < 4
        {
            break;
        }
        let frames = nbytes / 4;
        let bytes = frames * 4;
        // SAFETY: libpulse provides a writable buffer of `nbytes` bytes aligned
        // for 16-bit PCM frames; write bytes via copy_nonoverlapping or i16.
        let out = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<i16>(), frames * 2) };
        let target = f32::from_bits(state.target_gain.load(Ordering::Acquire)).clamp(0.0, 1.0);
        state.sound.read(&mut state.cursor, out);
        let mut gain = state.current_gain;
        for frame in out.chunks_exact_mut(2) {
            if gain < target {
                gain = (gain + state.ramp_step).min(target);
            } else if gain > target {
                gain = (gain - state.ramp_step).max(target);
            }
            for sample in frame {
                *sample = (f32::from(*sample) * gain).round() as i16;
            }
        }
        state.current_gain = gain;
        // SAFETY: ptr came from pa_stream_begin_write; passing free_cb = None
        // hands ownership back to libpulse.
        if unsafe { (state.api.stream_write)(stream, ptr, bytes, None, 0, PA_SEEK_RELATIVE) } < 0 {
            break;
        }
        remaining = remaining.saturating_sub(bytes);
    }
}

struct Query<S> {
    mainloop: *mut PaThreadedMainloop,
    signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    state: Mutex<S>,
}

impl<S> Query<S> {
    fn new(api: &PulseApi, mainloop: *mut PaThreadedMainloop, state: S) -> Self {
        Self {
            mainloop,
            signal: api.mainloop_signal,
            state: Mutex::new(state),
        }
    }

    unsafe fn signal(&self) {
        // SAFETY: mainloop is live during the callback.
        unsafe { (self.signal)(self.mainloop, 0) };
    }
}

#[derive(Default)]
struct SuccessState {
    done: bool,
    ok: bool,
}

unsafe extern "C" fn on_success(_ctx: *mut PaContext, ok: c_int, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live on the waiting stack frame until the operation completes.
    let q = unsafe { &*userdata.cast::<Query<SuccessState>>() };
    {
        let mut s = lock_unpoisoned(&q.state);
        s.done = true;
        s.ok = ok != 0;
    }
    // SAFETY: mainloop is live during the callback.
    unsafe { q.signal() };
}

unsafe extern "C" fn on_stream_success(_stream: *mut PaStream, ok: c_int, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live on the waiting stack frame until the operation completes.
    let q = unsafe { &*userdata.cast::<Query<SuccessState>>() };
    {
        let mut s = lock_unpoisoned(&q.state);
        s.done = true;
        s.ok = ok != 0;
    }
    // SAFETY: mainloop is live during the callback.
    unsafe { q.signal() };
}

#[derive(Default)]
struct ServerState {
    done: bool,
    sink: Option<CString>,
}

unsafe extern "C" fn on_server_info(
    _ctx: *mut PaContext,
    info: *const PaServerInfo,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live until wait_op finishes.
    let q = unsafe { &*userdata.cast::<Query<ServerState>>() };
    {
        let mut s = lock_unpoisoned(&q.state);
        if !info.is_null() {
            // SAFETY: libpulse owns info and its strings for callback life.
            let sink = unsafe { (*info).default_sink_name };
            if !sink.is_null() {
                s.sink = Some(unsafe { CStr::from_ptr(sink) }.to_owned());
            }
        }
        s.done = true;
    }
    // SAFETY: mainloop is live during callback.
    unsafe { q.signal() };
}

#[derive(Default)]
struct SinkState {
    done: bool,
    volume: Option<PaCVolume>,
    muted: bool,
}

unsafe extern "C" fn on_sink_info(
    _ctx: *mut PaContext,
    info: *const PaSinkInfoPrefix,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live until wait_op finishes.
    let q = unsafe { &*userdata.cast::<Query<SinkState>>() };
    let done = {
        let mut s = lock_unpoisoned(&q.state);
        if eol != 0 {
            s.done = true;
        } else if !info.is_null() {
            // SAFETY: libpulse owns info for callback life.
            let info = unsafe { &*info };
            if info.volume.channels > 0 {
                s.volume = Some(info.volume);
                s.muted = info.mute != 0;
            }
        }
        s.done
    };
    if done {
        // SAFETY: mainloop is live during callback.
        unsafe { q.signal() };
    }
}

struct SinkInputListState {
    done: bool,
    proplist_gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    own_index: u32,
    unmuted_others: Vec<u32>,
}

unsafe fn is_ringtone_proplist(
    gets: unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    proplist: *const PaProplist,
) -> bool {
    if proplist.is_null() {
        return false;
    }
    // SAFETY: proplist is valid for callback life.
    let role = unsafe { gets(proplist, c"media.role".as_ptr()) };
    if role.is_null() {
        return false;
    }
    // SAFETY: role is NUL-terminated for callback life.
    unsafe { CStr::from_ptr(role) == c"ringtone" }
}

unsafe extern "C" fn on_sink_input_list(
    _ctx: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Query remains live until wait_op finishes.
    let q = unsafe { &*userdata.cast::<Query<SinkInputListState>>() };
    let done = {
        let mut s = lock_unpoisoned(&q.state);
        if eol != 0 {
            s.done = true;
        } else if !info.is_null() {
            // SAFETY: libpulse owns info for callback life.
            let info = unsafe { &*info };
            let is_ringtone = unsafe { is_ringtone_proplist(s.proplist_gets, info.proplist) };
            if info.index != s.own_index && !is_ringtone && info.mute == 0 {
                s.unmuted_others.push(info.index);
            }
        }
        s.done
    };
    if done {
        // SAFETY: mainloop is live during callback.
        unsafe { q.signal() };
    }
}

struct SubState {
    api: Arc<PulseApi>,
    own_index: AtomicU32,
    muted_streams: Arc<Mutex<Vec<u32>>>,
}

unsafe extern "C" fn on_new_sink_input(
    ctx: *mut PaContext,
    info: *const PaSinkInputInfoPrefix,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() || eol != 0 || info.is_null() {
        return;
    }
    // SAFETY: SubState outlives the context and threaded mainloop.
    let sub = unsafe { &*userdata.cast::<SubState>() };
    // SAFETY: libpulse owns info for callback life.
    let info = unsafe { &*info };
    let own = sub.own_index.load(Ordering::Acquire);
    let is_ringtone = unsafe { is_ringtone_proplist(sub.api.proplist_gets, info.proplist) };
    if info.index != own && !is_ringtone && info.mute == 0 {
        let mut muted = lock_unpoisoned(&sub.muted_streams);
        if !muted.contains(&info.index) {
            muted.push(info.index);
        }
        drop(muted);
        // SAFETY: ctx is valid inside its callback; unref the fire-and-forget op.
        unsafe {
            let op =
                (sub.api.context_set_sink_input_mute)(ctx, info.index, 1, None, ptr::null_mut());
            if !op.is_null() {
                (sub.api.operation_unref)(op);
            }
        }
    }
}

unsafe extern "C" fn on_subscription(
    ctx: *mut PaContext,
    event: u32,
    index: u32,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    let facility = event & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    let kind = event & PA_SUBSCRIPTION_EVENT_TYPE_MASK;
    if facility != PA_SUBSCRIPTION_EVENT_SINK_INPUT || kind != PA_SUBSCRIPTION_EVENT_NEW {
        return;
    }
    // SAFETY: SubState outlives the context and threaded mainloop.
    let sub = unsafe { &*userdata.cast::<SubState>() };
    if index == sub.own_index.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: ctx is valid inside its callback; unref the async lookup op.
    unsafe {
        let op =
            (sub.api.context_get_sink_input_info)(ctx, index, Some(on_new_sink_input), userdata);
        if !op.is_null() {
            (sub.api.operation_unref)(op);
        }
    }
}

struct PulseSession {
    api: Arc<PulseApi>,
    mainloop: *mut PaThreadedMainloop,
    context: *mut PaContext,
    _signal_ctx: Box<SignalCtx>,
    started: bool,
}

impl PulseSession {
    fn connect(api: Arc<PulseApi>) -> Result<Self, &'static str> {
        // SAFETY: every PulseAudio handle is created and freed via matching APIs.
        unsafe {
            let mainloop = (api.mainloop_new)();
            if mainloop.is_null() {
                return Err("could not allocate PulseAudio mainloop");
            }
            let proplist = (api.proplist_new)();
            if !proplist.is_null() {
                (api.proplist_sets)(proplist, c"application.name".as_ptr(), c"Calls".as_ptr());
                (api.proplist_sets)(proplist, c"media.role".as_ptr(), c"ringtone".as_ptr());
            }
            let context = (api.context_new_with_proplist)(
                (api.mainloop_get_api)(mainloop),
                c"Calls".as_ptr(),
                proplist,
            );
            if !proplist.is_null() {
                (api.proplist_free)(proplist);
            }
            if context.is_null() {
                (api.mainloop_free)(mainloop);
                return Err("could not allocate PulseAudio context");
            }
            let mut signal_ctx = Box::new(SignalCtx {
                mainloop,
                signal: api.mainloop_signal,
            });
            (api.context_set_state_callback)(
                context,
                Some(on_context_state),
                (&mut *signal_ctx as *mut SignalCtx).cast(),
            );
            let mut session = Self {
                api,
                mainloop,
                context,
                _signal_ctx: signal_ctx,
                started: false,
            };
            if (session.api.context_connect)(context, ptr::null(), 0, ptr::null()) < 0
                || (session.api.mainloop_start)(mainloop) < 0
            {
                return Err("could not start PulseAudio connection");
            }
            session.started = true;
            (session.api.mainloop_lock)(mainloop);
            while context_state_is_good((session.api.context_get_state)(context))
                && (session.api.context_get_state)(context) != PA_CONTEXT_READY
            {
                (session.api.mainloop_wait)(mainloop);
            }
            let ready = (session.api.context_get_state)(context) == PA_CONTEXT_READY;
            (session.api.mainloop_unlock)(mainloop);
            if !ready {
                return Err("PulseAudio context did not become ready");
            }
            Ok(session)
        }
    }

    fn run_op<S>(
        &self,
        query: &Query<S>,
        mut is_done: impl FnMut(&S) -> bool,
        start: impl FnOnce(*mut PaContext, *mut c_void) -> *mut PaOperation,
    ) -> bool {
        // SAFETY: mainloop lock serializes context calls and unfinished ops are
        // cancelled before `query` leaves the stack.
        unsafe {
            (self.api.mainloop_lock)(self.mainloop);
            let op = start(self.context, (query as *const Query<S>).cast_mut().cast());
            let started = !op.is_null();
            if started {
                while !is_done(&lock_unpoisoned(&query.state))
                    && (self.api.operation_get_state)(op) == PA_OPERATION_RUNNING
                    && context_state_is_good((self.api.context_get_state)(self.context))
                {
                    (self.api.mainloop_wait)(self.mainloop);
                }
                if !is_done(&lock_unpoisoned(&query.state))
                    || (self.api.operation_get_state)(op) == PA_OPERATION_RUNNING
                {
                    (self.api.operation_cancel)(op);
                }
                (self.api.operation_unref)(op);
            }
            (self.api.mainloop_unlock)(self.mainloop);
            started
        }
    }

    fn apply_op(
        &self,
        start: impl FnOnce(*mut PaContext, SuccessCb, *mut c_void) -> *mut PaOperation,
    ) -> bool {
        let q = Query::new(&self.api, self.mainloop, SuccessState::default());
        self.run_op(
            &q,
            |s| s.done,
            |ctx, data| start(ctx, Some(on_success), data),
        ) && lock_unpoisoned(&q.state).ok
    }

    fn default_sink(&self) -> Option<SavedSink> {
        let sq = Query::new(&self.api, self.mainloop, ServerState::default());
        if !self.run_op(
            &sq,
            |s| s.done,
            |ctx, data| unsafe {
                (self.api.context_get_server_info)(ctx, Some(on_server_info), data)
            },
        ) {
            return None;
        }
        let name = lock_unpoisoned(&sq.state).sink.take()?;
        let kq = Query::new(&self.api, self.mainloop, SinkState::default());
        if !self.run_op(
            &kq,
            |s| s.done,
            |ctx, data| unsafe {
                (self.api.context_get_sink_info_by_name)(
                    ctx,
                    name.as_ptr(),
                    Some(on_sink_info),
                    data,
                )
            },
        ) {
            return None;
        }
        let state = lock_unpoisoned(&kq.state);
        let volume = state.volume?;
        // SAFETY: volume is a valid pa_cvolume copied from libpulse.
        let level = (f64::from(unsafe { (self.api.cvolume_avg)(&volume) })
            / f64::from(PA_VOLUME_NORM))
        .clamp(0.0, 1.0);
        Some(SavedSink {
            name,
            volume,
            muted: state.muted,
            level,
        })
    }

    fn boost_sink(&self, saved: &SavedSink) -> bool {
        let mut full = PaCVolume::default();
        // SAFETY: channel count came from the live sink record.
        unsafe {
            (self.api.cvolume_set)(&mut full, u32::from(saved.volume.channels), PA_VOLUME_NORM);
        }
        let unmuted = !saved.muted
            || self.apply_op(|ctx, cb, data| unsafe {
                (self.api.context_set_sink_mute_by_name)(ctx, saved.name.as_ptr(), 0, cb, data)
            });
        let raised = self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_volume_by_name)(ctx, saved.name.as_ptr(), &full, cb, data)
        });
        unmuted && raised
    }

    fn restore_sink(&self, saved: &SavedSink) -> bool {
        let vol = self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_volume_by_name)(
                ctx,
                saved.name.as_ptr(),
                &saved.volume,
                cb,
                data,
            )
        });
        let mute = self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_mute_by_name)(
                ctx,
                saved.name.as_ptr(),
                c_int::from(saved.muted),
                cb,
                data,
            )
        });
        vol && mute
    }

    fn close(&mut self) {
        // SAFETY: idempotent teardown of handles created by connect().
        unsafe {
            if !self.context.is_null() {
                if self.started {
                    (self.api.mainloop_lock)(self.mainloop);
                    (self.api.context_set_state_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_set_subscribe_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_disconnect)(self.context);
                    (self.api.mainloop_unlock)(self.mainloop);
                    (self.api.mainloop_stop)(self.mainloop);
                    self.started = false;
                } else {
                    (self.api.context_set_state_callback)(self.context, None, ptr::null_mut());
                    (self.api.context_set_subscribe_callback)(self.context, None, ptr::null_mut());
                }
                (self.api.context_unref)(self.context);
                self.context = ptr::null_mut();
            }
            if !self.mainloop.is_null() {
                (self.api.mainloop_free)(self.mainloop);
                self.mainloop = ptr::null_mut();
            }
        }
    }
}

impl Drop for PulseSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Restores a sink whose restoration failed because `callaudio` switched the
/// card profile on answer before the ringtone stopped.
pub fn restore_sink(saved: &SavedSink) -> bool {
    let Ok(api) = PulseApi::load().map(Arc::new) else {
        return false;
    };
    let Ok(session) = PulseSession::connect(api) else {
        return false;
    };
    session.restore_sink(saved)
}

/// Active ringtone playback session.
pub struct Ringer {
    session: PulseSession,
    stream: *mut PaStream,
    _stream_signal: Box<SignalCtx>,
    _write_state: Box<WriteState>,
    _sub_state: Box<SubState>,
    target_gain: Arc<AtomicU32>,
    muted_streams: Arc<Mutex<Vec<u32>>>,
    saved_sink: Option<SavedSink>,
    boosted: bool,
}

impl Ringer {
    /// Starts looping `sound` at `ring_volume` (0..=1). Returns `None` on
    /// audio-server error (logged to stderr).
    pub fn start(sound: Sound, ring_volume: f64) -> Option<Self> {
        let rate = sound.rate();
        let api = match PulseApi::load() {
            Ok(api) => Arc::new(api),
            Err(error) => {
                eprintln!("calls-manager: ringtone audio unavailable: {error}");
                return None;
            }
        };
        let session = match PulseSession::connect(Arc::clone(&api)) {
            Ok(session) => session,
            Err(error) => {
                eprintln!("calls-manager: ringtone audio: {error}");
                return None;
            }
        };

        let saved_sink = session.default_sink();
        let target_gain = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let muted_streams = Arc::new(Mutex::new(Vec::<u32>::new()));

        let mut stream_signal = Box::new(SignalCtx {
            mainloop: session.mainloop,
            signal: api.mainloop_signal,
        });
        let mut write_state = Box::new(WriteState {
            api: Arc::clone(&api),
            sound,
            cursor: 0,
            current_gain: 0.0,
            ramp_step: 1.0 / (rate as f32 * RAMP_SECS),
            target_gain: Arc::clone(&target_gain),
        });
        let mut sub_state = Box::new(SubState {
            api: Arc::clone(&api),
            own_index: AtomicU32::new(PA_INVALID_INDEX),
            muted_streams: Arc::clone(&muted_streams),
        });

        let spec = PaSampleSpec {
            format: PA_SAMPLE_S16LE,
            rate,
            channels: CHANNELS,
        };
        // ~50 ms target buffer so live volume steps and stop fade-outs respond quickly.
        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: (rate / 20) * u32::from(CHANNELS) * 2,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        let mut stream_vol = PaCVolume::default();
        // SAFETY: setting a valid 2-channel pa_cvolume to PA_VOLUME_NORM.
        unsafe {
            (api.cvolume_set)(&mut stream_vol, u32::from(CHANNELS), PA_VOLUME_NORM);
        }

        // Connect corked FIRST so Denial sees a `media.role=ringtone` stream
        // before any transient sink volume boost happens.
        let stream = unsafe {
            (api.mainloop_lock)(session.mainloop);
            let props = (api.proplist_new)();
            if !props.is_null() {
                (api.proplist_sets)(props, c"media.role".as_ptr(), c"ringtone".as_ptr());
                (api.proplist_sets)(props, c"media.name".as_ptr(), c"Ringtone".as_ptr());
                (api.proplist_sets)(props, c"application.name".as_ptr(), c"Calls".as_ptr());
            }
            let stream = (api.stream_new_with_proplist)(
                session.context,
                c"Ringtone".as_ptr(),
                &spec,
                ptr::null(),
                props,
            );
            if !props.is_null() {
                (api.proplist_free)(props);
            }
            if stream.is_null() {
                (api.mainloop_unlock)(session.mainloop);
                eprintln!("calls-manager: could not create PulseAudio playback stream");
                return None;
            }
            (api.stream_set_state_callback)(
                stream,
                Some(on_stream_state),
                (&mut *stream_signal as *mut SignalCtx).cast(),
            );
            (api.stream_set_write_callback)(
                stream,
                Some(on_stream_write),
                (&mut *write_state as *mut WriteState).cast(),
            );
            let flags = PA_STREAM_START_CORKED
                | PA_STREAM_INTERPOLATE_TIMING
                | PA_STREAM_AUTO_TIMING_UPDATE;
            let connected = (api.stream_connect_playback)(
                stream,
                ptr::null(),
                &attr,
                flags,
                &stream_vol,
                ptr::null_mut(),
            );
            if connected < 0 {
                (api.stream_set_state_callback)(stream, None, ptr::null_mut());
                (api.stream_set_write_callback)(stream, None, ptr::null_mut());
                (api.stream_unref)(stream);
                (api.mainloop_unlock)(session.mainloop);
                eprintln!("calls-manager: could not connect PulseAudio playback stream");
                return None;
            }
            while stream_state_is_good((api.stream_get_state)(stream))
                && (api.stream_get_state)(stream) != PA_STREAM_READY
                && context_state_is_good((api.context_get_state)(session.context))
            {
                (api.mainloop_wait)(session.mainloop);
            }
            let ready = (api.stream_get_state)(stream) == PA_STREAM_READY;
            let own_index = if ready {
                (api.stream_get_index)(stream)
            } else {
                PA_INVALID_INDEX
            };
            if !ready {
                (api.stream_set_state_callback)(stream, None, ptr::null_mut());
                (api.stream_set_write_callback)(stream, None, ptr::null_mut());
                (api.stream_disconnect)(stream);
                (api.stream_unref)(stream);
                (api.mainloop_unlock)(session.mainloop);
                eprintln!("calls-manager: PulseAudio playback stream did not become ready");
                return None;
            }
            sub_state.own_index.store(own_index, Ordering::Release);
            (api.context_set_subscribe_callback)(
                session.context,
                Some(on_subscription),
                (&mut *sub_state as *mut SubState).cast(),
            );
            (api.mainloop_unlock)(session.mainloop);
            stream
        };

        // Subscribe to new streams so media starting mid-ring is muted too.
        session.apply_op(|ctx, cb, data| unsafe {
            (api.context_subscribe)(ctx, PA_SUBSCRIPTION_MASK_SINK_INPUT, cb, data)
        });

        // Mute currently playing non-ringtone streams.
        let own_index = sub_state.own_index.load(Ordering::Acquire);
        let list_q = Query::new(
            &api,
            session.mainloop,
            SinkInputListState {
                done: false,
                proplist_gets: api.proplist_gets,
                own_index,
                unmuted_others: Vec::new(),
            },
        );
        if session.run_op(
            &list_q,
            |s| s.done,
            |ctx, data| unsafe {
                (api.context_get_sink_input_info_list)(ctx, Some(on_sink_input_list), data)
            },
        ) {
            let others = std::mem::take(&mut lock_unpoisoned(&list_q.state).unmuted_others);
            for id in others {
                if session.apply_op(|ctx, cb, data| unsafe {
                    (api.context_set_sink_input_mute)(ctx, id, 1, cb, data)
                }) {
                    let mut muted = lock_unpoisoned(&muted_streams);
                    if !muted.contains(&id) {
                        muted.push(id);
                    }
                }
            }
        }

        // Boost the default sink only when muted or quieter than the ring volume.
        let mut boosted = false;
        let sink_level = saved_sink.as_ref().map_or(1.0, |s| s.level);
        if let Some(saved) = &saved_sink
            && needs_sink_boost(ring_volume, saved.level, saved.muted)
        {
            boosted = session.boost_sink(saved);
        }

        let gain = pcm_gain_for(ring_volume, sink_level, boosted);
        target_gain.store(gain.to_bits(), Ordering::Release);

        let ringer = Self {
            session,
            stream,
            _stream_signal: stream_signal,
            _write_state: write_state,
            _sub_state: sub_state,
            target_gain,
            muted_streams,
            saved_sink,
            boosted,
        };
        ringer.cork(false);
        Some(ringer)
    }

    /// Updates the live ringtone loudness (0..=1) smoothly without restarting.
    pub fn set_volume(&mut self, ring_volume: f64) {
        let sink_level = self.saved_sink.as_ref().map_or(1.0, |s| s.level);
        if !self.boosted
            && let Some(saved) = &self.saved_sink
            && needs_sink_boost(ring_volume, saved.level, saved.muted)
        {
            self.boosted = self.session.boost_sink(saved);
        }
        let gain = pcm_gain_for(ring_volume, sink_level, self.boosted);
        self.target_gain.store(gain.to_bits(), Ordering::Release);
    }

    /// Stops playback smoothly and restores the sink and muted streams.
    /// Returns a `SavedSink` only if restoring the boosted sink failed (for
    /// example because `callaudio` already switched profiles on answer).
    pub fn stop(mut self) -> Option<SavedSink> {
        self.teardown()
    }

    fn cork(&self, pause: bool) {
        let q = Query::new(
            &self.session.api,
            self.session.mainloop,
            SuccessState::default(),
        );
        self.session.run_op(
            &q,
            |s| s.done,
            |_ctx, data| unsafe {
                (self.session.api.stream_cork)(
                    self.stream,
                    c_int::from(pause),
                    Some(on_stream_success),
                    data,
                )
            },
        );
    }

    fn flush(&self) {
        let q = Query::new(
            &self.session.api,
            self.session.mainloop,
            SuccessState::default(),
        );
        self.session.run_op(
            &q,
            |s| s.done,
            |_ctx, data| unsafe {
                (self.session.api.stream_flush)(self.stream, Some(on_stream_success), data)
            },
        );
    }

    fn teardown(&mut self) -> Option<SavedSink> {
        if self.stream.is_null() {
            return None;
        }
        // Fade out briefly to avoid any audible pop on stop.
        self.target_gain.store(0.0f32.to_bits(), Ordering::Release);
        std::thread::sleep(Duration::from_millis(25));
        self.cork(true);
        self.flush();

        // Restore the sink while the corked `media.role=ringtone` stream is
        // still registered, so Denial does not present the media volume HUD.
        let mut pending = None;
        if self.boosted
            && let Some(saved) = self.saved_sink.take()
            && !self.session.restore_sink(&saved)
        {
            pending = Some(saved);
        }
        self.boosted = false;

        let streams = std::mem::take(&mut *lock_unpoisoned(&self.muted_streams));
        for id in streams {
            self.session.apply_op(|ctx, cb, data| unsafe {
                (self.session.api.context_set_sink_input_mute)(ctx, id, 0, cb, data)
            });
        }

        // Disconnect stream before closing the context and stopping mainloop.
        // SAFETY: mainloop lock protects stream teardown; callbacks are cleared
        // before freeing WriteState / SignalCtx.
        unsafe {
            (self.session.api.mainloop_lock)(self.session.mainloop);
            (self.session.api.stream_set_state_callback)(self.stream, None, ptr::null_mut());
            (self.session.api.stream_set_write_callback)(self.stream, None, ptr::null_mut());
            (self.session.api.stream_disconnect)(self.stream);
            (self.session.api.stream_unref)(self.stream);
            (self.session.api.mainloop_unlock)(self.session.mainloop);
        }
        self.stream = ptr::null_mut();
        self.session.close();
        pending
    }
}

impl Drop for Ringer {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perceptual_gain_matches_cubic_curve_with_and_without_boost() {
        assert_eq!(pcm_gain_for(0.0, 0.5, false), 0.0);
        assert_eq!(pcm_gain_for(0.0, 1.0, true), 0.0);
        // Media at 80%, Ring at 40% (no boost): heard = 0.8^3 * (0.4/0.8)^3 = 0.4^3.
        let g = pcm_gain_for(0.4, 0.8, false);
        let heard = 0.8_f32.powi(3) * g;
        assert!((heard - 0.4_f32.powi(3)).abs() < 1e-5, "heard={heard}");
        // Media at 0% (boosted to 100%), Ring at 80%: heard = 1.0^3 * 0.8^3 = 0.8^3.
        let g_boost = pcm_gain_for(0.8, 0.0, true);
        assert!((g_boost - 0.8_f32.powi(3)).abs() < 1e-5);
    }

    #[test]
    fn the_built_in_tone_goes_around() {
        let sound = Sound::BuiltIn(Arc::new(Ringtone {
            pcm: vec![1, 2, 3, 4],
        }));
        let (mut at, mut out) = (2, [0; 6]);
        sound.read(&mut at, &mut out);
        assert_eq!((out, at), ([3, 4, 1, 2, 3, 4], 0));
    }

    #[test]
    fn boost_only_when_muted_or_quieter_than_ring() {
        assert!(!needs_sink_boost(0.0, 0.0, true));
        assert!(!needs_sink_boost(0.5, 0.8, false));
        assert!(!needs_sink_boost(0.8, 0.8, false));
        assert!(needs_sink_boost(0.8, 0.5, false));
        assert!(needs_sink_boost(0.5, 0.8, true));
    }
}
