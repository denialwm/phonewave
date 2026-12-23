//! What the player asks of a hardware decoder, whichever interface it
//! speaks: frames in buffers the compositor can read as they are.

use std::io;
use std::os::fd::BorrowedFd;

use crate::mp4::Track;

/// One plane of a decoded frame.
pub struct FramePlane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
}

/// A decoded NV12 frame's memory: luma, then interleaved chroma.
pub struct Picture<'a> {
    pub planes: [FramePlane<'a>; 2],
    /// How the memory is tiled; None is plain rows.
    pub modifier: Option<u64>,
    /// The picture's rectangle in the buffer: x, y, width, height.
    pub visible: [u32; 4],
}

pub trait Decoder {
    /// Decodes ahead as far as free buffers allow, reading samples from
    /// `track` and starting over at its end.
    fn advance(&mut self, track: &Track) -> io::Result<()>;

    /// The next frame to show, by buffer index. The buffer is the caller's
    /// until `release`.
    fn next_frame(&mut self) -> io::Result<Option<u32>>;

    /// The memory behind a buffer index. It never changes.
    fn picture(&self, index: u32) -> Picture<'_>;

    /// Gives a frame's buffer back to be written again.
    fn release(&mut self, index: u32) -> io::Result<()>;

    /// What to poll for a decoder that works on its own; None when
    /// `advance` does the work.
    fn poll(&self) -> Option<libc::pollfd>;
}
