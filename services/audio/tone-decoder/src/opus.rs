//! Opus packets through `libopus.so.0`, loaded when a file needs it: PipeWire
//! already depends on it, and a system without it refuses Opus files only.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

use symphonia::core::errors::Error;
use symphonia::core::formats::Packet;

/// libopus decodes to this rate whatever was encoded.
pub const RATE: u32 = 48_000;

/// The most frames one packet can hold: 120 ms.
const MOST: usize = 5_760;
const OPUS_SET_GAIN: c_int = 4_034;

#[repr(C)]
struct OpusDecoder {
    _private: [u8; 0],
}

struct Library {
    create: unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut OpusDecoder,
    destroy: unsafe extern "C" fn(*mut OpusDecoder),
    ctl: unsafe extern "C" fn(*mut OpusDecoder, c_int, ...) -> c_int,
    decode: unsafe extern "C" fn(*mut OpusDecoder, *const u8, i32, *mut i16, c_int, c_int) -> c_int,
}

/// libopus, kept once loaded.
fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            // SAFETY: the names are NUL-terminated, the handle is never closed,
            // and each pointer is only turned into its own function's type.
            unsafe {
                let handle =
                    libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if handle.is_null() {
                    return None;
                }
                let find = |name: &std::ffi::CStr| -> Option<NonNull<c_void>> {
                    NonNull::new(libc::dlsym(handle, name.as_ptr()))
                };
                Some(Library {
                    create: std::mem::transmute::<
                        NonNull<c_void>,
                        unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut OpusDecoder,
                    >(find(c"opus_decoder_create")?),
                    destroy: std::mem::transmute::<
                        NonNull<c_void>,
                        unsafe extern "C" fn(*mut OpusDecoder),
                    >(find(c"opus_decoder_destroy")?),
                    ctl: std::mem::transmute::<
                        NonNull<c_void>,
                        unsafe extern "C" fn(*mut OpusDecoder, c_int, ...) -> c_int,
                    >(find(c"opus_decoder_ctl")?),
                    decode: std::mem::transmute::<
                        NonNull<c_void>,
                        unsafe extern "C" fn(
                            *mut OpusDecoder,
                            *const u8,
                            i32,
                            *mut i16,
                            c_int,
                            c_int,
                        ) -> c_int,
                    >(find(c"opus_decode")?),
                })
            }
        })
        .as_ref()
}

#[cfg(test)]
pub fn available() -> bool {
    library().is_some()
}

pub struct Decoder {
    library: &'static Library,
    decoder: NonNull<OpusDecoder>,
    pcm: Vec<i16>,
    /// Frames of the stream still to come.
    left: u64,
}

impl Decoder {
    /// `header` is the stream's OpusHead packet, `end` the granule position
    /// of its end if that is known.
    pub fn new(header: &[u8], end: Option<u64>) -> Result<Self, String> {
        // More than two channels are several Opus streams in one packet.
        if header.len() < 19 || !(1..=2).contains(&header[9]) {
            return Err("Opus with more than two channels".into());
        }
        let library = library().ok_or("no libopus.so.0 for an Opus file")?;
        let mut error = 0;
        // Two channels whatever was encoded: libopus puts one on both.
        // SAFETY: a rate and channel count libopus takes, and a place for the error.
        let decoder = unsafe { (library.create)(RATE as i32, 2, &mut error) };
        let decoder = NonNull::new(decoder).ok_or(format!("libopus error {error}"))?;
        let gain = c_int::from(i16::from_le_bytes([header[16], header[17]]));
        // SAFETY: the decoder was just made, and this request takes one int.
        unsafe { (library.ctl)(decoder.as_ptr(), OPUS_SET_GAIN, gain) };
        // The position counts the frames the encoder put before the sound,
        // which symphonia trims at the start and leaves over at the end.
        let before = u64::from(u16::from_le_bytes([header[10], header[11]]));
        Ok(Self {
            library,
            decoder,
            pcm: vec![0; MOST * 2],
            left: end.map_or(u64::MAX, |end| end.saturating_sub(before)),
        })
    }

    /// The stereo samples of `packet`, without what the file says to trim.
    pub fn decode(&mut self, packet: &Packet) -> Result<&[i16], Error> {
        let data = packet.buf();
        if data.is_empty() {
            return Ok(&[]);
        }
        let length =
            i32::try_from(data.len()).map_err(|_| Error::DecodeError("opus packet too long"))?;
        // SAFETY: data is `length` bytes, and pcm holds MOST stereo frames.
        let frames = unsafe {
            (self.library.decode)(
                self.decoder.as_ptr(),
                data.as_ptr(),
                length,
                self.pcm.as_mut_ptr(),
                MOST as c_int,
                0,
            )
        };
        let frames =
            usize::try_from(frames).map_err(|_| Error::DecodeError("opus packet damaged"))?;
        let start = (packet.trim_start() as usize).min(frames);
        let end = frames - (packet.trim_end() as usize).min(frames - start);
        let end = end.min(start.saturating_add(usize::try_from(self.left).unwrap_or(usize::MAX)));
        self.left -= (end - start) as u64;
        Ok(&self.pcm[start * 2..end * 2])
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: made by create, and gone after this.
        unsafe { (self.library.destroy)(self.decoder.as_ptr()) };
    }
}
