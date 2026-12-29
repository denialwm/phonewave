//! alsa-lib and libpipewire, through src/native.c.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

unsafe extern "C" {
    fn callaudio_ucm_find(
        verb: *const c_char,
        card: *mut c_int,
        volume: *mut c_char,
        volume_len: usize,
        mute: *mut c_char,
        mute_len: usize,
    ) -> c_int;
    fn callaudio_ctl_get(
        card: c_int,
        id: *const c_char,
        value: *mut c_long,
        min: *mut c_long,
        max: *mut c_long,
    ) -> c_int;
    fn callaudio_ctl_set(card: c_int, id: *const c_char, value: c_long) -> c_int;
    fn callaudio_ucm_device_value(
        card: c_int,
        verb: *const c_char,
        device: *const c_char,
        name: *const c_char,
        out: *mut c_char,
        len: usize,
    ) -> c_int;
    fn callaudio_pcm_hold(name: *const c_char, handle: *mut *mut c_void) -> c_int;
    fn callaudio_pcm_release(handle: *mut c_void);
    fn callaudio_call_hold(name: *const c_char, handle: *mut *mut c_void) -> c_int;
    fn callaudio_call_release(handle: *mut c_void);
    fn callaudio_cards_watch() -> c_int;
    fn callaudio_cards_wait(fd: c_int) -> c_int;
    fn callaudio_pw_profile(
        card: c_int,
        want: *const c_char,
        device: *const c_char,
        previous: *mut c_char,
        previous_len: usize,
    ) -> c_int;
    fn callaudio_pw_tone_start(
        burst: *const i16,
        burst_frames: usize,
        cycle_frames: usize,
        sample_rate: u32,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn callaudio_pw_tone_stop(handle: *mut c_void);
}

fn check(ret: c_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::from_raw_os_error(-ret))
    } else {
        Ok(())
    }
}

fn c(text: &str) -> io::Result<CString> {
    CString::new(text).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn text(buffer: &[u8]) -> String {
    CStr::from_bytes_until_nul(buffer)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A sound card with a voice call verb, and the controls the verb's devices
/// name: `PlaybackVolume` and `CaptureSwitch`, empty when it names none.
#[derive(Debug)]
pub struct Card {
    pub index: i32,
    pub volume: String,
    pub mute: String,
}

/// Watches the sound card nodes, to wait for a card that is not up yet.
pub struct CardWatch(OwnedFd);

impl CardWatch {
    pub fn new() -> io::Result<Self> {
        let fd = unsafe { callaudio_cards_watch() };
        check(fd)?;
        Ok(CardWatch(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Returns once the sound card nodes changed.
    pub fn wait(&self) -> io::Result<()> {
        check(unsafe { callaudio_cards_wait(self.0.as_raw_fd()) })
    }
}

pub fn find_card(verb: &str) -> io::Result<Card> {
    let verb = c(verb)?;
    let (mut index, mut volume, mut mute) = (0, [0u8; 256], [0u8; 256]);
    check(unsafe {
        callaudio_ucm_find(
            verb.as_ptr(),
            &mut index,
            volume.as_mut_ptr().cast(),
            volume.len(),
            mute.as_mut_ptr().cast(),
            mute.len(),
        )
    })?;
    Ok(Card {
        index,
        volume: text(&volume),
        mute: text(&mute),
    })
}

/// A control's value and range.
pub struct Control {
    pub value: i64,
    pub min: i64,
    pub max: i64,
}

pub fn get(card: i32, id: &str) -> io::Result<Control> {
    let id = c(id)?;
    let (mut value, mut min, mut max) = (0, 0, 0);
    check(unsafe { callaudio_ctl_get(card, id.as_ptr(), &mut value, &mut min, &mut max) })?;
    Ok(Control { value, min, max })
}

pub fn set(card: i32, id: &str, value: i64) -> io::Result<()> {
    let id = c(id)?;
    check(unsafe { callaudio_ctl_set(card, id.as_ptr(), value) })
}

/// The value `name` of UCM device `device` in `verb`; empty when it has none.
pub fn device_value(card: i32, verb: &str, device: &str, name: &str) -> io::Result<String> {
    let (verb, device, name) = (c(verb)?, c(device)?, c(name)?);
    let mut out = [0u8; 256];
    check(unsafe {
        callaudio_ucm_device_value(
            card,
            verb.as_ptr(),
            device.as_ptr(),
            name.as_ptr(),
            out.as_mut_ptr().cast(),
            out.len(),
        )
    })?;
    Ok(text(&out))
}

/// A capture PCM kept running, unread, until dropped.
pub struct Hold(*mut c_void);

impl Hold {
    pub fn new(pcm: &str) -> io::Result<Self> {
        let pcm = c(pcm)?;
        let mut handle = std::ptr::null_mut();
        check(unsafe { callaudio_pcm_hold(pcm.as_ptr(), &mut handle) })?;
        Ok(Hold(handle))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        unsafe { callaudio_pcm_release(self.0) }
    }
}

// The PCM handle is only used to close it, from whichever thread drops it.
unsafe impl Send for Hold {}
unsafe impl Sync for Hold {}

/// A voice PCM held prepared in both directions, moving no data, until
/// dropped: the call runs while it is held.
pub struct CallHold(*mut c_void);

impl CallHold {
    pub fn new(pcm: &str) -> io::Result<Self> {
        let pcm = c(pcm)?;
        let mut handle = std::ptr::null_mut();
        check(unsafe { callaudio_call_hold(pcm.as_ptr(), &mut handle) })?;
        Ok(CallHold(handle))
    }
}

impl Drop for CallHold {
    fn drop(&mut self) {
        unsafe { callaudio_call_release(self.0) }
    }
}

// As Hold: the handle is only used to close it.
unsafe impl Send for CallHold {}
unsafe impl Sync for CallHold {}

/// A repeating PipeWire playback tone (outgoing ringback), stopped on drop.
pub struct RingbackTone(*mut c_void);

impl RingbackTone {
    pub fn start(burst: &[i16], cycle_frames: usize, sample_rate: u32) -> io::Result<Self> {
        let mut handle = std::ptr::null_mut();
        check(unsafe {
            callaudio_pw_tone_start(
                burst.as_ptr(),
                burst.len(),
                cycle_frames,
                sample_rate,
                &mut handle,
            )
        })?;
        Ok(RingbackTone(handle))
    }
}

impl Drop for RingbackTone {
    fn drop(&mut self) {
        unsafe { callaudio_pw_tone_stop(self.0) }
    }
}

// The PipeWire thread loop is stopped and freed cleanly on whichever thread drops it.
unsafe impl Send for RingbackTone {}
unsafe impl Sync for RingbackTone {}

/// Puts the card's PipeWire device on `profile` for now, without making it
/// the stored choice. Returns the profile it had.
pub fn set_profile(card: i32, profile: &str) -> io::Result<String> {
    pw_profile(card, profile, None)
}

/// As [`set_profile`], on the best of `verb`'s profiles that has the UCM
/// device `device`.
pub fn set_profile_with(card: i32, verb: &str, device: &str) -> io::Result<String> {
    pw_profile(card, verb, Some(device))
}

fn pw_profile(card: i32, profile: &str, device: Option<&str>) -> io::Result<String> {
    let profile = c(profile)?;
    let device = device.map(c).transpose()?;
    let mut previous = [0u8; 256];
    check(unsafe {
        callaudio_pw_profile(
            card,
            profile.as_ptr(),
            device.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            previous.as_mut_ptr().cast(),
            previous.len(),
        )
    })?;
    Ok(text(&previous))
}
