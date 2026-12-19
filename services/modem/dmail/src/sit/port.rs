//! A SIT control port: one WWAN character device of the Shannon driver, one
//! SIT frame per read or write. See DESIGN.md, SIT.
//!
//! Frame, little endian: u16 type, u16 id, u16 length with the header, u16
//! token. A response then carries a u32 error; requests carry a zero there
//! too. An indication has the 8-byte header only.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use async_io::{Async, Timer};
use futures_lite::future;

const REQUEST: u16 = 0;
const RESPONSE: u16 = 1;
const INDICATION: u16 = 2;
const LONG_HEADER: usize = 12;
const SHORT_HEADER: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Response {
        id: u16,
        token: u16,
        error: u32,
        payload: Vec<u8>,
    },
    Indication {
        id: u16,
        payload: Vec<u8>,
    },
}

/// A request frame: the long header, error 0, then the payload.
pub fn encode(id: u16, token: u16, payload: &[u8]) -> Vec<u8> {
    let len = (LONG_HEADER + payload.len()) as u16;
    let mut out = Vec::with_capacity(len as usize);
    for v in [REQUEST, id, len, token] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode(buf: &[u8]) -> Result<Frame, Error> {
    if buf.len() < SHORT_HEADER {
        return Err(Error::Malformed("short header"));
    }
    let le16 = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
    let (kind, id, len, token) = (le16(0), le16(2), le16(4) as usize, le16(6));
    if len != buf.len() {
        return Err(Error::Malformed("length mismatch"));
    }
    match kind {
        RESPONSE => {
            if len < LONG_HEADER {
                return Err(Error::Malformed("short response"));
            }
            let error = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
            Ok(Frame::Response {
                id,
                token,
                error,
                payload: buf[LONG_HEADER..].to_vec(),
            })
        }
        INDICATION => Ok(Frame::Indication {
            id,
            payload: buf[SHORT_HEADER..].to_vec(),
        }),
        _ => Err(Error::Malformed("unexpected frame type")),
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The CP answered with this error.
    Sit(u32),
    Timeout,
    Malformed(&'static str),
    /// The port went away: the CP left ONLINE.
    Gone,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Sit(code) => write!(f, "SIT error {code:#x}"),
            Error::Timeout => f.write_str("no answer from the modem"),
            Error::Malformed(what) => write!(f, "malformed SIT frame: {what}"),
            Error::Gone => f.write_str("the modem's SIT port went away"),
        }
    }
}

impl std::error::Error for Error {}

struct Waiting {
    id: u16,
    token: u16,
    tx: async_channel::Sender<Result<Vec<u8>, Error>>,
}

/// The open port. Whoever waits on it, a request or `indication`, reads the
/// device and routes what arrives, as `qmi::Client` does.
pub struct Port {
    dev: Async<File>,
    next_token: Cell<u16>,
    waiting: RefCell<VecDeque<Waiting>>,
    queued: async_channel::Sender<(u16, Vec<u8>)>,
    indications: async_channel::Receiver<(u16, Vec<u8>)>,
    gone: Cell<bool>,
    cpif: bool,
}

impl Port {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        let (queued, indications) = async_channel::unbounded();
        Ok(Self {
            dev: Async::new(file)?,
            next_token: Cell::new(1),
            waiting: RefCell::default(),
            queued,
            indications,
            gone: Cell::new(false),
            cpif: Path::new("/sys/devices/platform/cpif").exists(),
        })
    }

    /// Reads and routes frames until the device fails.
    async fn pump(&self) -> Error {
        let mut buf = vec![0u8; 65536];
        loop {
            if self.gone.get() {
                return Error::Gone;
            }
            let n = match self.dev.read_with(|f| (&*f).read(&mut buf)).await {
                // CPIF (the S5300) answers an empty queue with a zero-length
                // read after a short wait, not with EAGAIN: that is no frame
                // yet, not the port ending. The port ending is ENODEV/EIO.
                // Yield before asking again: the zero read is ready at once,
                // and looping on it would keep this future from ever polling
                // the request's timeout.
                Ok(0) if !self.cpif => return self.went_away(),
                Ok(0) => {
                    Timer::after(Duration::from_millis(20)).await;
                    continue;
                }
                Ok(n) => n,
                Err(e) if removed(&e) => return self.went_away(),
                Err(e) => return Error::Io(e),
            };
            trace('<', &buf[..n]);
            match decode(&buf[..n]) {
                Ok(Frame::Response {
                    id,
                    token,
                    error,
                    payload,
                }) => self.answer(id, token, error, payload),
                Ok(Frame::Indication { id, payload }) => {
                    let _ = self.queued.try_send((id, payload));
                }
                Err(e) => eprintln!("dmail: SIT: {e}"),
            }
        }
    }

    fn went_away(&self) -> Error {
        // Later requests fail at once; waiting ones learn it from their pump.
        self.gone.set(true);
        Error::Gone
    }

    /// Hands a response to its request: by token, else to the oldest request
    /// for that id, should the CP not echo a token.
    fn answer(&self, id: u16, token: u16, error: u32, payload: Vec<u8>) {
        let mut waiting = self.waiting.borrow_mut();
        let at = waiting
            .iter()
            .position(|w| w.id == id && w.token == token)
            .or_else(|| waiting.iter().position(|w| w.id == id));
        let Some(at) = at else {
            return;
        };
        let w = waiting.remove(at).expect("position is in range");
        let _ = w.tx.try_send(match error {
            0 => Ok(payload),
            code => Err(Error::Sit(code)),
        });
    }

    /// The next indication: its id and payload.
    pub async fn indication(&self) -> Result<(u16, Vec<u8>), Error> {
        future::or(
            async { self.indications.recv().await.map_err(|_| Error::Gone) },
            async { Err(self.pump().await) },
        )
        .await
    }

    /// Sends a request and waits for its response's payload.
    pub async fn request(
        &self,
        id: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error> {
        if self.gone.get() {
            return Err(Error::Gone);
        }
        let token = self.next_token.get();
        self.next_token.set(token.wrapping_add(1).max(1));
        let (tx, rx) = async_channel::bounded(1);
        self.waiting
            .borrow_mut()
            .push_back(Waiting { id, token, tx });
        let _forget = Forget { port: self, token };
        let frame = encode(id, token, payload);
        trace('>', &frame);
        match self.dev.write_with(|f| (&*f).write(&frame)).await {
            Ok(n) if n == frame.len() => {}
            Ok(_) => return Err(Error::Malformed("short write")),
            Err(e) if removed(&e) => return Err(self.went_away()),
            Err(e) => return Err(Error::Io(e)),
        }
        let reply = async { rx.recv().await.unwrap_or(Err(Error::Timeout)) };
        let pump = async { Err(self.pump().await) };
        let timer = async {
            Timer::after(timeout).await;
            Err(Error::Timeout)
        };
        future::or(future::or(reply, pump), timer).await
    }
}

/// Set by `dmail --trace-sit`: each SIT frame's first bytes are logged.
pub static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn trace(dir: char, frame: &[u8]) {
    if !TRACE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let head: String = frame.iter().take(48).map(|b| format!("{b:02x}")).collect();
    eprintln!("dmail: SIT {dir} {} bytes {head}", frame.len());
}

/// A port the kernel removed answers ENODEV, or EIO to a read that was
/// waiting as it went (Pixel 6, rmmod).
fn removed(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENODEV | libc::EIO))
}

/// Drops a request's slot however the wait ends.
struct Forget<'a> {
    port: &'a Port,
    token: u16,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.port
            .waiting
            .borrow_mut()
            .retain(|w| w.token != self.token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_request_as_p3c_sent_it() {
        // GET_IMEI with token 0x101, answered on the phone (phase 3c).
        assert_eq!(
            encode(0x0401, 0x0101, &[]),
            [0, 0, 1, 4, 12, 0, 1, 1, 0, 0, 0, 0]
        );
    }

    #[test]
    fn decodes_responses_and_indications() {
        let rsp = [1, 0, 1, 8, 14, 0, 2, 1, 0, 0, 0, 0, 0xaa, 0xbb];
        assert_eq!(
            decode(&rsp).unwrap(),
            Frame::Response {
                id: 0x0801,
                token: 0x0102,
                error: 0,
                payload: vec![0xaa, 0xbb]
            }
        );
        let ind = [2, 0, 6, 9, 9, 0, 0, 0, 7];
        assert_eq!(
            decode(&ind).unwrap(),
            Frame::Indication {
                id: 0x0906,
                payload: vec![7]
            }
        );
    }

    #[test]
    fn rejects_bad_frames() {
        assert!(decode(&[1, 0, 1, 8]).is_err());
        // Length field says 20, the frame is 12.
        assert!(decode(&[1, 0, 1, 8, 20, 0, 0, 0, 0, 0, 0, 0]).is_err());
        // A response needs the long header.
        assert!(decode(&[1, 0, 1, 8, 8, 0, 0, 0]).is_err());
        assert!(decode(&[0, 0, 1, 8, 8, 0, 0, 0]).is_err());
    }
}
