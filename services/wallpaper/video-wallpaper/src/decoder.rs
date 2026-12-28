//! What the player asks of a hardware decoder, whichever interface it
//! speaks: frames in buffers the compositor can read as they are.

use std::io;
use std::os::fd::BorrowedFd;

use crate::mp4::{Color, Track};
use crate::nv12::Nv12;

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
    /// What the stream says of its colors.
    pub color: Color,
}

pub trait Decoder {
    /// What decodes, for the log, once there is a frame.
    fn describe(&self) -> String;

    /// Decodes ahead as far as free buffers allow, reading the samples in
    /// `track`'s range over and over.
    fn advance(&mut self, track: &Track) -> io::Result<()>;

    /// The next frame `track` shows, by buffer index. The buffer is the
    /// caller's until `release`.
    fn next_frame(&mut self, track: &Track) -> io::Result<Option<u32>>;

    /// The memory behind a buffer index. It never changes.
    fn picture(&self, index: u32) -> Picture<'_>;

    /// Copies a frame that is the caller's to plain memory.
    fn read(&self, index: u32) -> io::Result<Nv12>;

    /// Gives a frame's buffer back to be written again.
    fn release(&mut self, index: u32) -> io::Result<()>;

    /// What to poll for a decoder that works on its own; None when
    /// `advance` does the work.
    fn poll(&self) -> Option<libc::pollfd>;
}
