//! The receiver's three layers of framing, outside in: SSI frames on the
//! wire, TLVs in a frame's payload, and MeIf messages in the byte stream two
//! of those TLVs carry. All of it is pure: the engine feeds bytes in and
//! sends what comes out.

/// A frame starts `b0 00` and ends `b0 01`; inside, these three bytes go
/// as `b0` and a code.
const ESC: u8 = 0xb0;
const START: u8 = 0x00;
const END: u8 = 0x01;
const ESCAPED: [(u8, u8); 3] = [(0xb0, 0x03), (0x11, 0x04), (0x13, 0x05)];

/// Frame flags. A reliable frame carries a counter the receiver acks; an
/// ack carries `ACKED` and the counter in `ACK_OF`.
pub const RELIABLE: u16 = 0x02;
const ACKED: u16 = 0x01;
const ACK_OF: u16 = 0x04;
/// The length's high byte follows.
const LONG: u16 = 0x40;
/// Flags of more than a byte: their high byte follows the low one.
const WIDE: u16 = 0x80;
/// The two zero fields of a sync frame.
pub const SYNC: u16 = 0x300;
/// Each flag of these brings one byte, in this order.
const FIELDS: [u16; 9] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x100, 0x200];

/// CRC-8, polynomial 0x4d, sent with its nibbles swapped.
pub fn crc8(bytes: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in bytes {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 {
                (c << 1) ^ 0x4d
            } else {
                c << 1
            };
        }
    }
    c.rotate_left(4)
}

/// One frame on the wire: `b0 00 | seq | body | crc | b0 01`, escaped. The
/// body is the length's low byte, the flags, their fields and the payload.
pub fn frame(seq: u8, flags: u16, counter: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut flags = flags | if len > 0xff { LONG } else { 0 };
    if flags > 0xff {
        flags |= WIDE;
    }
    let mut body = vec![len as u8, flags as u8];
    if flags & WIDE != 0 {
        body.push((flags >> 8) as u8);
    }
    for f in FIELDS {
        if flags & f != 0 {
            body.push(match f {
                RELIABLE => counter,
                LONG => (len >> 8) as u8,
                _ => 0,
            });
        }
    }
    body.extend_from_slice(payload);
    let crc = crc8(&body);

    let mut out = vec![ESC, START];
    for b in std::iter::once(seq).chain(body).chain([crc]) {
        match ESCAPED.iter().find(|(raw, _)| *raw == b) {
            Some((_, code)) => out.extend([ESC, *code]),
            None => out.push(b),
        }
    }
    out.extend([ESC, END]);
    out
}

/// A frame as read: the counter it acks, if it is an ack, and its payload.
#[derive(Debug, PartialEq)]
pub struct Frame {
    pub ack: Option<u8>,
    pub payload: Vec<u8>,
}

/// Cuts the receiver's byte stream into frames.
#[derive(Default)]
pub struct Deframer {
    inside: bool,
    escape: bool,
    buf: Vec<u8>,
}

/// No frame is longer than this; a longer run is noise.
const MAX_FRAME: usize = 8192;

impl Deframer {
    /// Takes bytes; gives every complete frame whose CRC is good, and how
    /// many were dropped for a bad one.
    pub fn push(&mut self, bytes: &[u8], frames: &mut Vec<Frame>) -> usize {
        let mut bad = 0;
        for &b in bytes {
            if self.escape {
                self.escape = false;
                match b {
                    START => {
                        self.inside = true;
                        self.buf.clear();
                        continue;
                    }
                    END if self.inside => {
                        self.inside = false;
                        match parse(&self.buf) {
                            Some(f) => frames.push(f),
                            None => bad += 1,
                        }
                        continue;
                    }
                    ESC if !self.inside => {
                        self.escape = true;
                        continue;
                    }
                    _ if !self.inside => continue,
                    _ => {}
                }
                let raw = ESCAPED.iter().find(|(_, code)| *code == b);
                self.add(raw.map_or(b, |(raw, _)| *raw));
            } else if b == ESC {
                self.escape = true;
            } else if self.inside {
                self.add(b);
            }
        }
        bad
    }

    fn add(&mut self, b: u8) {
        if self.buf.len() < MAX_FRAME {
            self.buf.push(b);
        } else {
            self.inside = false;
        }
    }
}

/// `seq | body | crc`, unescaped.
fn parse(f: &[u8]) -> Option<Frame> {
    let (&crc, rest) = f.split_last()?;
    let body = rest.get(1..)?;
    if body.len() < 2 || crc8(body) != crc {
        return None;
    }
    let mut len = usize::from(body[0]);
    let mut flags = u16::from(body[1]);
    let mut at = 2;
    if flags & WIDE != 0 {
        flags |= u16::from(*body.get(at)?) << 8;
        at += 1;
    }
    let mut fields = [0u8; FIELDS.len()];
    for (i, f) in FIELDS.iter().enumerate() {
        if flags & f != 0 {
            fields[i] = *body.get(at)?;
            at += 1;
        }
    }
    let field = |f: u16| fields[FIELDS.iter().position(|x| *x == f).unwrap_or(0)];
    if flags & LONG != 0 {
        len |= usize::from(field(LONG)) << 8;
    }
    let ack = (flags & ACKED != 0 && flags & ACK_OF != 0).then(|| field(ACK_OF));
    let payload = body.get(at..at + len).map_or_else(Vec::new, <[u8]>::to_vec);
    Some(Frame { ack, payload })
}

/// One TLV: `id | len | value`, the length in 15 bits (high byte first, top
/// bit set) from 128 bytes on.
pub fn tlv(id: u8, value: &[u8]) -> Vec<u8> {
    let n = value.len();
    let mut out = vec![id];
    if n < 0x80 {
        out.push(n as u8);
    } else {
        out.extend([0x80 | (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(value);
    out
}

/// The TLVs of a payload, up to the first that does not fit.
pub fn tlvs(mut p: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&id, rest) = p.split_first()?;
        let (&len, mut rest) = rest.split_first()?;
        let mut len = usize::from(len);
        if len & 0x80 != 0 {
            let (&low, r) = rest.split_first()?;
            len = (len & 0x7f) << 8 | usize::from(low);
            rest = r;
        }
        if rest.len() < len {
            p = &[];
            return None;
        }
        let (value, r) = rest.split_at(len);
        p = r;
        Some((id, value))
    })
}

/// TLVs that carry the MeIf stream: host to receiver, receiver to host.
/// Their value is a u16 length and a piece of the stream.
pub const MEIF_OUT: u8 = 0x1e;
pub const MEIF_IN: u8 = 0x1f;
/// The most stream one `MEIF_OUT` carries.
pub const MEIF_PIECE: usize = 1000;

/// A MeIf message in the stream starts `c0 c1` and ends `c0 c4`; `c0`
/// inside goes twice.
const M_ESC: u8 = 0xc0;
const M_START: u8 = 0xc1;
const M_END: u8 = 0xc4;

/// A MeIf message as sent: `id | len | sum | data | seq`, all u16 little
/// endian, where len counts from id to the end of data and sum is the 16-bit
/// sum of those bytes but its own.
pub fn meif(id: u16, data: &[u8], seq: u16) -> Vec<u8> {
    let len = (data.len() + 6) as u16;
    let mut m = Vec::with_capacity(data.len() + 8);
    m.extend(id.to_le_bytes());
    m.extend(len.to_le_bytes());
    m.extend([0, 0]);
    m.extend_from_slice(data);
    let sum = m.iter().fold(0u16, |s, &b| s.wrapping_add(b.into()));
    m[4..6].copy_from_slice(&sum.to_le_bytes());
    m.extend(seq.to_le_bytes());

    let mut out = vec![M_ESC, M_START];
    for b in m {
        if b == M_ESC {
            out.push(M_ESC);
        }
        out.push(b);
    }
    out.extend([M_ESC, M_END]);
    out
}

/// A MeIf message as read: its id and data, and whether its sum was right
/// (the receiver's sums are sometimes off; the message still counts).
#[derive(Debug, PartialEq)]
pub struct Message {
    pub id: u16,
    pub data: Vec<u8>,
    pub sum_ok: bool,
}

#[derive(Default)]
enum MState {
    #[default]
    Outside,
    OutsideEsc,
    Inside,
    InsideEsc,
}

/// Cuts the receiver's MeIf stream into messages.
#[derive(Default)]
pub struct Demeif {
    state: MState,
    buf: Vec<u8>,
}

/// The longest message kept.
const MAX_MESSAGE: usize = 16384;

impl Demeif {
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<Message>) {
        for &b in bytes {
            self.state = match (std::mem::take(&mut self.state), b) {
                (MState::Outside, M_ESC) => MState::OutsideEsc,
                (MState::Outside, _) => MState::Outside,
                (MState::OutsideEsc, M_START) => {
                    self.buf.clear();
                    MState::Inside
                }
                (MState::OutsideEsc, M_ESC) => MState::OutsideEsc,
                (MState::OutsideEsc, _) => MState::Outside,
                (MState::Inside, M_ESC) => MState::InsideEsc,
                (MState::Inside, b) => self.add(b),
                (MState::InsideEsc, M_END) => {
                    out.extend(message(&self.buf));
                    MState::Outside
                }
                // A new start: the last message never ended.
                (MState::InsideEsc, M_START) => {
                    self.buf.clear();
                    MState::Inside
                }
                (MState::InsideEsc, M_ESC) => self.add(M_ESC),
                (MState::InsideEsc, _) => MState::Outside,
            };
        }
    }

    fn add(&mut self, b: u8) -> MState {
        if self.buf.len() >= MAX_MESSAGE {
            return MState::Outside;
        }
        self.buf.push(b);
        MState::Inside
    }
}

fn message(m: &[u8]) -> Option<Message> {
    let u16_at = |i: usize| Some(u16::from_le_bytes([*m.get(i)?, *m.get(i + 1)?]));
    let id = u16_at(0)?;
    let len = usize::from(u16_at(2)?);
    if len < 6 || len + 2 != m.len() {
        return None;
    }
    let sum = m[..len]
        .iter()
        .enumerate()
        .filter(|(i, _)| !(4..6).contains(i))
        .fold(0u16, |s, (_, &b)| s.wrapping_add(b.into()));
    Some(Message {
        id,
        data: m[6..len].to_vec(),
        sum_ok: Some(sum) == u16_at(4),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deframe(bytes: &[u8]) -> Vec<Frame> {
        let mut frames = Vec::new();
        assert_eq!(Deframer::default().push(bytes, &mut frames), 0);
        frames
    }

    #[test]
    fn frames_round_trip() {
        // Bytes that need escaping, in the payload and the length.
        let payload: Vec<u8> = (0..300u16)
            .map(|i| [0xb0, 0x11, 0x13, i as u8][i as usize % 4])
            .collect();
        let wire = frame(0x13, RELIABLE, 0xb0, &payload);
        assert_eq!(&wire[..2], &[ESC, START]);
        assert_eq!(&wire[wire.len() - 2..], &[ESC, END]);
        let inside = &wire[2..wire.len() - 2];
        assert!(!inside.iter().any(|&b| b == 0x11 || b == 0x13));
        let f = deframe(&wire);
        assert_eq!(f, vec![Frame { ack: None, payload }]);
    }

    #[test]
    fn reads_an_ack() {
        // An ack of counter 7: flags ACKED | ACK_OF, their two fields.
        let mut body = vec![0, 0x05, 0, 7];
        let crc = crc8(&body);
        body.insert(0, 1);
        body.push(crc);
        let mut wire = vec![ESC, START];
        wire.extend(body);
        wire.extend([ESC, END]);
        assert_eq!(
            deframe(&wire),
            vec![Frame {
                ack: Some(7),
                payload: vec![]
            }]
        );
    }

    #[test]
    fn sync_has_its_two_fields() {
        let wire = frame(0, SYNC, 0, &[0x00, 0x01]);
        // seq, len 2, flags 0x80 (wide), 0x03, two zero fields, payload, crc.
        assert_eq!(&wire[2..9], &[0, 2, 0x80, 0x03, 0, 0, 0]);
    }

    #[test]
    fn drops_a_bad_crc_and_noise() {
        let mut wire = vec![0x55, ESC, 0x07];
        let mut good = frame(1, 0, 0, &[1, 2, 3]);
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 3] ^= 1;
        wire.append(&mut bad);
        wire.append(&mut good);
        let mut frames = Vec::new();
        assert_eq!(Deframer::default().push(&wire, &mut frames), 1);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload, vec![1, 2, 3]);
    }

    #[test]
    fn frames_split_anywhere() {
        let wire = frame(5, 0, 0, &[0xb0, 0xb0, 9]);
        for cut in 0..wire.len() {
            let mut d = Deframer::default();
            let mut frames = Vec::new();
            d.push(&wire[..cut], &mut frames);
            d.push(&wire[cut..], &mut frames);
            assert_eq!(frames.len(), 1, "cut at {cut}");
            assert_eq!(frames[0].payload, vec![0xb0, 0xb0, 9]);
        }
    }

    #[test]
    fn tlvs_round_trip() {
        let long = vec![7u8; 200];
        let mut p = tlv(0x05, &[1, 2]);
        p.extend(tlv(0x1f, &long));
        p.extend(tlv(0x00, &[]));
        let got: Vec<_> = tlvs(&p).collect();
        assert_eq!(
            got,
            vec![(0x05, &[1u8, 2][..]), (0x1f, &long[..]), (0x00, &[][..])]
        );
        // A TLV longer than what is left ends the list.
        assert_eq!(tlvs(&[0x05, 9, 1]).count(), 0);
    }

    #[test]
    fn meif_round_trips() {
        let data = [0xc0, 1, 0xc0, 0xc0, 2];
        let stream = meif(0x8101, &data, 0x1c0);
        let mut got = Vec::new();
        let mut d = Demeif::default();
        // Noise before, and the stream in two pieces.
        d.push(&[0x00, 0xc0, 0x12], &mut got);
        d.push(&stream[..4], &mut got);
        d.push(&stream[4..], &mut got);
        assert_eq!(
            got,
            vec![Message {
                id: 0x8101,
                data: data.to_vec(),
                sum_ok: true
            }]
        );
    }

    #[test]
    fn meif_restarts_on_a_new_start() {
        let mut stream = vec![M_ESC, M_START, 1, 2, 3];
        stream.extend(meif(0x0004, &[1, 0, 5, 0], 2));
        let mut got = Vec::new();
        Demeif::default().push(&stream, &mut got);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 0x0004);
    }

    #[test]
    fn meif_bad_sum_still_counts() {
        let mut stream = meif(0x000d, b"hi", 0);
        stream[6] ^= 0xff;
        let mut got = Vec::new();
        Demeif::default().push(&stream, &mut got);
        assert!(!got[0].sum_ok);
        assert_eq!(got[0].data, b"hi");
    }
}
