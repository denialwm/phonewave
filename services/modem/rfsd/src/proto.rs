//! The RFS wire format. Every frame starts with an 8-byte header, little
//! endian: u16 command, u16 sequence number, u32 length of what follows. The
//! port carries one frame per read and per write.

/// AP to modem: data read from a file. Modem to AP: the ack of that data.
pub const READ: u16 = 1;
/// AP to modem: asks for the next piece to write. Modem to AP: that piece.
pub const WRITE: u16 = 2;
/// A request's outcome, either way.
pub const STATUS: u16 = 3;
/// Modem to AP: open a file. {u32 id, u32 ?, char path[256], u32 flags at
/// 0x108}; a short frame has no flags, taken as 0x42 (O_RDWR | O_CREAT).
pub const OPEN: u16 = 4;
/// Modem to AP: close a file. {u32 id}
pub const CLOSE: u16 = 5;
/// Modem to AP: read or write. {u32 id, i32 offset (-1: where the last one
/// ended), u32 size, u32 op}
pub const IO: u16 = 6;
/// Modem to AP: NV protect, backup and the like, answered with success.
pub const NV_CONTROL: [u16; 4] = [7, 8, 0x101, 0x102];

pub const OP_READ: u32 = 1;
pub const OP_WRITE: u32 = 2;

/// The most file data one frame carries.
pub const CHUNK: usize = 2012;
pub const HEADER: usize = 8;
/// open(2)'s O_CREAT, as the modem sends it.
pub const O_CREAT: u32 = 0x40;
pub const DEFAULT_FLAGS: u32 = 0x42;
/// Where an OPEN frame keeps its flags, and the path's place and size.
pub const FLAGS_AT: usize = 0x108;
pub const PATH_AT: usize = 8;
pub const PATH_LEN: usize = 256;

/// Status codes.
pub const OK: u32 = 0;
pub const BAD_PATH: u32 = 1;
pub const IO_ERROR: u32 = 3;
pub const NOT_ALLOWED: u32 = 4;
pub const BAD_ID: u32 = 6;
pub const EOF: u32 = 8;

pub struct Frame<'a> {
    pub cmd: u16,
    pub seq: u16,
    /// What follows the header, cut to the length the header gives.
    pub payload: &'a [u8],
}

pub fn parse(b: &[u8]) -> Option<Frame<'_>> {
    if b.len() < HEADER {
        return None;
    }
    let cmd = u16::from_le_bytes([b[0], b[1]]);
    let seq = u16::from_le_bytes([b[2], b[3]]);
    let len = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
    let end = HEADER.saturating_add(len).min(b.len());
    Some(Frame {
        cmd,
        seq,
        payload: &b[HEADER..end],
    })
}

pub fn u32_at(p: &[u8], at: usize) -> Option<u32> {
    let b = p.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn frame(cmd: u16, seq: u16, len: u32, words: &[u32], data: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(HEADER + 4 * words.len() + data.len());
    f.extend_from_slice(&cmd.to_le_bytes());
    f.extend_from_slice(&seq.to_le_bytes());
    f.extend_from_slice(&len.to_le_bytes());
    for w in words {
        f.extend_from_slice(&w.to_le_bytes());
    }
    f.extend_from_slice(data);
    f
}

/// A status. The answer to an OPEN adds the file's size after it, and the
/// length field still says 8, as the stock server sends it.
pub fn status(seq: u16, status: u32, id: u32, size: Option<u32>) -> Vec<u8> {
    match size {
        Some(size) => frame(STATUS, seq, 8, &[status, id, size], &[]),
        None => frame(STATUS, seq, 8, &[status, id], &[]),
    }
}

/// File data for a read: {u32 id, u32 offset, u32 n, data[n]}.
pub fn read_data(seq: u16, id: u32, offset: u32, data: &[u8]) -> Vec<u8> {
    let len = (12 + data.len()) as u32;
    frame(READ, seq, len, &[id, offset, data.len() as u32], data)
}

/// Asks the modem for the next piece of a write: {u32 id, u32 offset, u32 n}.
pub fn write_request(seq: u16, id: u32, offset: u32, n: u32) -> Vec<u8> {
    frame(WRITE, seq, 12, &[id, offset, n], &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let f = read_data(7, 2, 100, b"abc");
        let p = parse(&f).unwrap();
        assert_eq!((p.cmd, p.seq), (READ, 7));
        assert_eq!(p.payload.len(), 15);
        assert_eq!(u32_at(p.payload, 0), Some(2));
        assert_eq!(u32_at(p.payload, 4), Some(100));
        assert_eq!(u32_at(p.payload, 8), Some(3));
        assert_eq!(&p.payload[12..], b"abc");
    }

    #[test]
    fn open_status_keeps_length_eight() {
        let f = status(1, OK, 3, Some(4096));
        assert_eq!(f.len(), 20);
        assert_eq!(u32_at(&f, 4), Some(8));
        assert_eq!(u32_at(&f, 16), Some(4096));
    }

    #[test]
    fn short_and_overlong_frames() {
        assert!(parse(&[1, 0, 0]).is_none());
        // A length past the end is cut to what arrived.
        let p = parse(&[4, 0, 1, 0, 0xff, 0, 0, 0, 9]).unwrap();
        assert_eq!(p.payload, &[9]);
        assert_eq!(u32_at(p.payload, 0), None);
    }
}
