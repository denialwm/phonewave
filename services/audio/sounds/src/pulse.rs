//! PulseAudio, which PipeWire serves too, through `libpulse.so.0`: the parts
//! that [`crate::player`] uses. The library is loaded when something plays, so
//! a program that only makes tones does not need it.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) const PA_SAMPLE_FLOAT32LE: c_int = 5;
pub(crate) const PA_VOLUME_NORM: u32 = 65_536;
pub(crate) const PA_CONTEXT_READY: c_int = 4;
pub(crate) const PA_STREAM_READY: c_int = 2;
pub(crate) const PA_OPERATION_RUNNING: c_int = 0;
pub(crate) const PA_STREAM_START_CORKED: u32 = 1;
pub(crate) const PA_STREAM_INTERPOLATE_TIMING: u32 = 2;
pub(crate) const PA_STREAM_AUTO_TIMING_UPDATE: u32 = 8;
pub(crate) const PA_STREAM_DONT_MOVE: u32 = 0x0200;
/// The device itself applies the volume, after the server has made whole
/// samples: headphones over Bluetooth.
pub(crate) const PA_SINK_HW_VOLUME_CTRL: c_int = 0x0001;
pub(crate) const PA_SEEK_RELATIVE: c_int = 0;
pub(crate) const PA_SUBSCRIPTION_MASK_SINK_INPUT: u32 = 1 << 2;
pub(crate) const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x0f;
pub(crate) const PA_SUBSCRIPTION_EVENT_TYPE_MASK: u32 = 0x30;
pub(crate) const PA_SUBSCRIPTION_EVENT_NEW: u32 = 0x00;
pub(crate) const PA_SUBSCRIPTION_EVENT_SINK_INPUT: u32 = 2;

#[repr(C)]
pub(crate) struct PaThreadedMainloop {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct PaMainloopApi {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct PaContext {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct PaStream {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct PaOperation {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct PaProplist {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PaSampleSpec {
    pub(crate) format: c_int,
    pub(crate) rate: u32,
    pub(crate) channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PaChannelMap {
    pub(crate) channels: u8,
    pub(crate) map: [c_int; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PaCVolume {
    pub(crate) channels: u8,
    pub(crate) values: [u32; 32],
}

#[repr(C)]
pub(crate) struct PaBufferAttr {
    pub(crate) maxlength: u32,
    pub(crate) tlength: u32,
    pub(crate) prebuf: u32,
    pub(crate) minreq: u32,
    pub(crate) fragsize: u32,
}

#[repr(C)]
pub(crate) struct PaServerInfo {
    pub(crate) user_name: *const c_char,
    pub(crate) host_name: *const c_char,
    pub(crate) server_version: *const c_char,
    pub(crate) server_name: *const c_char,
    pub(crate) sample_spec: PaSampleSpec,
    pub(crate) default_sink_name: *const c_char,
    pub(crate) default_source_name: *const c_char,
    pub(crate) cookie: u32,
    pub(crate) channel_map: PaChannelMap,
}

#[repr(C)]
pub(crate) struct PaSinkInfoPrefix {
    pub(crate) name: *const c_char,
    pub(crate) index: u32,
    pub(crate) description: *const c_char,
    pub(crate) sample_spec: PaSampleSpec,
    pub(crate) channel_map: PaChannelMap,
    pub(crate) owner_module: u32,
    pub(crate) volume: PaCVolume,
    pub(crate) mute: c_int,
    pub(crate) monitor_source: u32,
    pub(crate) monitor_source_name: *const c_char,
    pub(crate) latency: u64,
    pub(crate) driver: *const c_char,
    pub(crate) flags: c_int,
}

#[repr(C)]
pub(crate) struct PaSinkInputInfoPrefix {
    pub(crate) index: u32,
    pub(crate) name: *const c_char,
    pub(crate) owner_module: u32,
    pub(crate) client: u32,
    pub(crate) sink: u32,
    pub(crate) sample_spec: PaSampleSpec,
    pub(crate) channel_map: PaChannelMap,
    pub(crate) volume: PaCVolume,
    pub(crate) buffer_usec: u64,
    pub(crate) sink_usec: u64,
    pub(crate) resample_method: *const c_char,
    pub(crate) driver: *const c_char,
    pub(crate) mute: c_int,
    pub(crate) proplist: *mut PaProplist,
    pub(crate) corked: c_int,
}

pub(crate) type ContextStateCb = Option<unsafe extern "C" fn(*mut PaContext, *mut c_void)>;
pub(crate) type StreamStateCb = Option<unsafe extern "C" fn(*mut PaStream, *mut c_void)>;
pub(crate) type StreamWriteCb = Option<unsafe extern "C" fn(*mut PaStream, usize, *mut c_void)>;
pub(crate) type StreamSuccessCb = Option<unsafe extern "C" fn(*mut PaStream, c_int, *mut c_void)>;
pub(crate) type ServerInfoCb =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaServerInfo, *mut c_void)>;
pub(crate) type SinkInfoCb =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInfoPrefix, c_int, *mut c_void)>;
pub(crate) type SinkInputInfoCb =
    Option<unsafe extern "C" fn(*mut PaContext, *const PaSinkInputInfoPrefix, c_int, *mut c_void)>;
pub(crate) type SuccessCb = Option<unsafe extern "C" fn(*mut PaContext, c_int, *mut c_void)>;
pub(crate) type SubscriptionCb =
    Option<unsafe extern "C" fn(*mut PaContext, u32, u32, *mut c_void)>;
pub(crate) type FreeCb = Option<unsafe extern "C" fn(*mut c_void)>;

pub(crate) struct PulseApi {
    pub(crate) handle: *mut c_void,
    pub(crate) mainloop_new: unsafe extern "C" fn() -> *mut PaThreadedMainloop,
    pub(crate) mainloop_free: unsafe extern "C" fn(*mut PaThreadedMainloop),
    pub(crate) mainloop_start: unsafe extern "C" fn(*mut PaThreadedMainloop) -> c_int,
    pub(crate) mainloop_stop: unsafe extern "C" fn(*mut PaThreadedMainloop),
    pub(crate) mainloop_lock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    pub(crate) mainloop_unlock: unsafe extern "C" fn(*mut PaThreadedMainloop),
    pub(crate) mainloop_wait: unsafe extern "C" fn(*mut PaThreadedMainloop),
    pub(crate) mainloop_signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    pub(crate) mainloop_get_api:
        unsafe extern "C" fn(*mut PaThreadedMainloop) -> *mut PaMainloopApi,
    pub(crate) proplist_new: unsafe extern "C" fn() -> *mut PaProplist,
    pub(crate) proplist_free: unsafe extern "C" fn(*mut PaProplist),
    pub(crate) proplist_sets:
        unsafe extern "C" fn(*mut PaProplist, *const c_char, *const c_char) -> c_int,
    pub(crate) proplist_gets:
        unsafe extern "C" fn(*const PaProplist, *const c_char) -> *const c_char,
    pub(crate) context_new_with_proplist: unsafe extern "C" fn(
        *mut PaMainloopApi,
        *const c_char,
        *const PaProplist,
    ) -> *mut PaContext,
    pub(crate) context_unref: unsafe extern "C" fn(*mut PaContext),
    pub(crate) context_connect:
        unsafe extern "C" fn(*mut PaContext, *const c_char, u32, *const c_void) -> c_int,
    pub(crate) context_disconnect: unsafe extern "C" fn(*mut PaContext),
    pub(crate) context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    pub(crate) context_set_state_callback:
        unsafe extern "C" fn(*mut PaContext, ContextStateCb, *mut c_void),
    pub(crate) context_set_subscribe_callback:
        unsafe extern "C" fn(*mut PaContext, SubscriptionCb, *mut c_void),
    pub(crate) context_subscribe:
        unsafe extern "C" fn(*mut PaContext, u32, SuccessCb, *mut c_void) -> *mut PaOperation,
    pub(crate) context_get_server_info:
        unsafe extern "C" fn(*mut PaContext, ServerInfoCb, *mut c_void) -> *mut PaOperation,
    pub(crate) context_get_sink_info_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        SinkInfoCb,
        *mut c_void,
    ) -> *mut PaOperation,
    pub(crate) context_set_sink_volume_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaCVolume,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    pub(crate) context_set_sink_mute_by_name: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        c_int,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    pub(crate) context_get_sink_input_info_list:
        unsafe extern "C" fn(*mut PaContext, SinkInputInfoCb, *mut c_void) -> *mut PaOperation,
    pub(crate) context_get_sink_input_info:
        unsafe extern "C" fn(*mut PaContext, u32, SinkInputInfoCb, *mut c_void) -> *mut PaOperation,
    pub(crate) context_set_sink_input_mute: unsafe extern "C" fn(
        *mut PaContext,
        u32,
        c_int,
        SuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    pub(crate) stream_new_with_proplist: unsafe extern "C" fn(
        *mut PaContext,
        *const c_char,
        *const PaSampleSpec,
        *const PaChannelMap,
        *mut PaProplist,
    ) -> *mut PaStream,
    pub(crate) stream_unref: unsafe extern "C" fn(*mut PaStream),
    pub(crate) stream_set_state_callback:
        unsafe extern "C" fn(*mut PaStream, StreamStateCb, *mut c_void),
    pub(crate) stream_set_write_callback:
        unsafe extern "C" fn(*mut PaStream, StreamWriteCb, *mut c_void),
    pub(crate) stream_connect_playback: unsafe extern "C" fn(
        *mut PaStream,
        *const c_char,
        *const PaBufferAttr,
        u32,
        *const PaCVolume,
        *mut PaStream,
    ) -> c_int,
    pub(crate) stream_disconnect: unsafe extern "C" fn(*mut PaStream) -> c_int,
    pub(crate) stream_get_state: unsafe extern "C" fn(*const PaStream) -> c_int,
    pub(crate) stream_get_index: unsafe extern "C" fn(*const PaStream) -> u32,
    pub(crate) stream_cork: unsafe extern "C" fn(
        *mut PaStream,
        c_int,
        StreamSuccessCb,
        *mut c_void,
    ) -> *mut PaOperation,
    pub(crate) stream_drain:
        unsafe extern "C" fn(*mut PaStream, StreamSuccessCb, *mut c_void) -> *mut PaOperation,
    pub(crate) stream_flush:
        unsafe extern "C" fn(*mut PaStream, StreamSuccessCb, *mut c_void) -> *mut PaOperation,
    pub(crate) stream_begin_write:
        unsafe extern "C" fn(*mut PaStream, *mut *mut c_void, *mut usize) -> c_int,
    pub(crate) stream_write:
        unsafe extern "C" fn(*mut PaStream, *const c_void, usize, FreeCb, i64, c_int) -> c_int,
    pub(crate) operation_cancel: unsafe extern "C" fn(*mut PaOperation),
    pub(crate) operation_get_state: unsafe extern "C" fn(*const PaOperation) -> c_int,
    pub(crate) operation_unref: unsafe extern "C" fn(*mut PaOperation),
    pub(crate) cvolume_set: unsafe extern "C" fn(*mut PaCVolume, u32, u32) -> *mut PaCVolume,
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
    pub(crate) fn load() -> Result<Self, String> {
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
                stream_drain: sym!("pa_stream_drain"),
                stream_flush: sym!("pa_stream_flush"),
                stream_begin_write: sym!("pa_stream_begin_write"),
                stream_write: sym!("pa_stream_write"),
                operation_cancel: sym!("pa_operation_cancel"),
                operation_get_state: sym!("pa_operation_get_state"),
                operation_unref: sym!("pa_operation_unref"),
                cvolume_set: sym!("pa_cvolume_set"),
            })
        }
    }
}

/// An output: its volume, one value a channel, and whether it is muted.
pub(crate) struct Sink {
    pub(crate) name: CString,
    pub(crate) volume: Vec<u32>,
    pub(crate) muted: bool,
    /// Whether the device applies the volume, not the server.
    pub(crate) hardware: bool,
}

pub(crate) fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn context_state_is_good(state: c_int) -> bool {
    (0..=PA_CONTEXT_READY).contains(&state)
}

pub(crate) fn stream_state_is_good(state: c_int) -> bool {
    (0..=PA_STREAM_READY).contains(&state)
}

pub(crate) struct SignalCtx {
    pub(crate) mainloop: *mut PaThreadedMainloop,
    pub(crate) signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
}

pub(crate) unsafe extern "C" fn on_context_state(_ctx: *mut PaContext, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: SignalCtx lives until the context callback is cleared and mainloop stopped.
    unsafe {
        let ctx = &*userdata.cast::<SignalCtx>();
        (ctx.signal)(ctx.mainloop, 0);
    }
}

pub(crate) unsafe extern "C" fn on_stream_state(_stream: *mut PaStream, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: SignalCtx lives until the stream callback is cleared and mainloop stopped.
    unsafe {
        let ctx = &*userdata.cast::<SignalCtx>();
        (ctx.signal)(ctx.mainloop, 0);
    }
}

pub(crate) struct Query<S> {
    pub(crate) mainloop: *mut PaThreadedMainloop,
    pub(crate) signal: unsafe extern "C" fn(*mut PaThreadedMainloop, c_int),
    pub(crate) state: Mutex<S>,
}

impl<S> Query<S> {
    pub(crate) fn new(api: &PulseApi, mainloop: *mut PaThreadedMainloop, state: S) -> Self {
        Self {
            mainloop,
            signal: api.mainloop_signal,
            state: Mutex::new(state),
        }
    }

    pub(crate) unsafe fn signal(&self) {
        // SAFETY: mainloop is live during the callback.
        unsafe { (self.signal)(self.mainloop, 0) };
    }
}

#[derive(Default)]
pub(crate) struct SuccessState {
    pub(crate) done: bool,
    pub(crate) ok: bool,
}

pub(crate) unsafe extern "C" fn on_success(_ctx: *mut PaContext, ok: c_int, userdata: *mut c_void) {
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

pub(crate) unsafe extern "C" fn on_stream_success(
    _stream: *mut PaStream,
    ok: c_int,
    userdata: *mut c_void,
) {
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
pub(crate) struct ServerState {
    pub(crate) done: bool,
    pub(crate) sink: Option<CString>,
}

pub(crate) unsafe extern "C" fn on_server_info(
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
pub(crate) struct SinkState {
    pub(crate) done: bool,
    pub(crate) volume: Option<PaCVolume>,
    pub(crate) muted: bool,
    pub(crate) hardware: bool,
}

pub(crate) unsafe extern "C" fn on_sink_info(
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
                s.hardware = info.flags & PA_SINK_HW_VOLUME_CTRL != 0;
            }
        }
        s.done
    };
    if done {
        // SAFETY: mainloop is live during callback.
        unsafe { q.signal() };
    }
}

pub(crate) struct PulseSession {
    pub(crate) api: Arc<PulseApi>,
    pub(crate) mainloop: *mut PaThreadedMainloop,
    pub(crate) context: *mut PaContext,
    _signal_ctx: Box<SignalCtx>,
    pub(crate) started: bool,
}

impl PulseSession {
    /// Connects as the program called `name`.
    pub(crate) fn connect(api: Arc<PulseApi>, name: &CStr) -> Result<Self, &'static str> {
        // SAFETY: every PulseAudio handle is created and freed via matching APIs.
        unsafe {
            let mainloop = (api.mainloop_new)();
            if mainloop.is_null() {
                return Err("could not allocate PulseAudio mainloop");
            }
            let proplist = (api.proplist_new)();
            if !proplist.is_null() {
                (api.proplist_sets)(proplist, c"application.name".as_ptr(), name.as_ptr());
            }
            let context = (api.context_new_with_proplist)(
                (api.mainloop_get_api)(mainloop),
                name.as_ptr(),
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

    pub(crate) fn run_op<S>(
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

    pub(crate) fn apply_op(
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

    /// The output in use.
    pub(crate) fn default_sink(&self) -> Option<Sink> {
        let query = Query::new(&self.api, self.mainloop, ServerState::default());
        self.run_op(
            &query,
            |s| s.done,
            |ctx, data| unsafe {
                (self.api.context_get_server_info)(ctx, Some(on_server_info), data)
            },
        );
        let name = lock_unpoisoned(&query.state).sink.take()?;
        self.sink(name)
    }

    /// The output called `name`.
    pub(crate) fn sink(&self, name: CString) -> Option<Sink> {
        let query = Query::new(&self.api, self.mainloop, SinkState::default());
        self.run_op(
            &query,
            |s| s.done,
            |ctx, data| unsafe {
                (self.api.context_get_sink_info_by_name)(
                    ctx,
                    name.as_ptr(),
                    Some(on_sink_info),
                    data,
                )
            },
        );
        let state = lock_unpoisoned(&query.state);
        let volume = state.volume?;
        Some(Sink {
            name,
            volume: volume.values[..usize::from(volume.channels).min(volume.values.len())].to_vec(),
            muted: state.muted,
            hardware: state.hardware,
        })
    }

    /// Sets an output's volume, one value a channel.
    pub(crate) fn set_sink_volume(&self, name: &CStr, volume: &[u32]) -> bool {
        let mut all = PaCVolume::default();
        for (channel, value) in all.values.iter_mut().zip(volume) {
            *channel = *value;
            all.channels += 1;
        }
        self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_volume_by_name)(ctx, name.as_ptr(), &all, cb, data)
        })
    }

    pub(crate) fn mute_sink(&self, name: &CStr, muted: bool) -> bool {
        self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_mute_by_name)(
                ctx,
                name.as_ptr(),
                c_int::from(muted),
                cb,
                data,
            )
        })
    }

    /// False also when that stream has gone.
    pub(crate) fn mute_stream(&self, index: u32, muted: bool) -> bool {
        self.apply_op(|ctx, cb, data| unsafe {
            (self.api.context_set_sink_input_mute)(ctx, index, c_int::from(muted), cb, data)
        })
    }

    /// Waits until the server has taken all of `stream`'s sound and played it.
    pub(crate) fn drain(&self, stream: *mut PaStream) {
        self.stream_op(|data| unsafe {
            (self.api.stream_drain)(stream, Some(on_stream_success), data)
        });
    }

    pub(crate) fn cork(&self, stream: *mut PaStream, pause: bool) {
        self.stream_op(|data| unsafe {
            (self.api.stream_cork)(stream, c_int::from(pause), Some(on_stream_success), data)
        });
    }

    pub(crate) fn flush(&self, stream: *mut PaStream) {
        self.stream_op(|data| unsafe {
            (self.api.stream_flush)(stream, Some(on_stream_success), data)
        });
    }

    fn stream_op(&self, start: impl FnOnce(*mut c_void) -> *mut PaOperation) {
        let query = Query::new(&self.api, self.mainloop, SuccessState::default());
        self.run_op(&query, |s| s.done, |_, data| start(data));
    }

    pub(crate) fn close(&mut self) {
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
