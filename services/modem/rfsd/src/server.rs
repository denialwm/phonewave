//! The modem's file requests, one frame at a time. A read or a write goes in
//! pieces of at most CHUNK bytes: the AP sends a piece and the modem acks it
//! (read), or the AP asks for a piece and the modem sends it (write); the
//! last ack or piece is answered with a status under the request's sequence
//! number.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::files::{Store, nv_name};
use crate::proto::{self, Frame, u32_at};

pub trait Port {
    fn send(&mut self, frame: &[u8]) -> io::Result<()>;
}

#[derive(PartialEq)]
enum Op {
    Idle,
    Read,
    Write,
}

struct Open {
    file: File,
    path: PathBuf,
    writable: bool,
    /// The sequence number of the read or write under way.
    seq: u16,
    op: Op,
    left: u32,
}

pub struct Server<P> {
    port: P,
    store: Store,
    files: HashMap<u32, Open>,
}

impl<P: Port> Server<P> {
    pub fn new(port: P, store: Store) -> Self {
        Server {
            port,
            store,
            files: HashMap::new(),
        }
    }

    /// Handles one frame. Errors are the port's only: a file that fails is
    /// answered with a status.
    pub fn handle(&mut self, b: &[u8]) -> io::Result<()> {
        let Some(f) = proto::parse(b) else {
            eprintln!("rfsd: short frame of {} bytes", b.len());
            return Ok(());
        };
        let id = u32_at(f.payload, 0);
        match (f.cmd, id) {
            (proto::OPEN, Some(id)) => self.open(&f, id),
            (proto::CLOSE, Some(id)) => {
                match self.files.remove(&id) {
                    Some(o) => eprintln!("rfsd: CLOSE {id} {}", o.path.display()),
                    None => eprintln!("rfsd: CLOSE {id}, not open"),
                }
                self.status(f.seq, proto::OK, id)
            }
            (proto::IO, Some(id)) => self.io(&f, id),
            (proto::READ, _) => self.read_ack(&f),
            (proto::WRITE, _) => self.write_piece(&f),
            (proto::STATUS, _) => {
                let st = u32_at(f.payload, 0).map_or(-1, i64::from);
                let id = u32_at(f.payload, 4).map_or(-1, i64::from);
                eprintln!("rfsd: status {st} from the modem for {id}");
                Ok(())
            }
            (c, id) if proto::NV_CONTROL.contains(&c) => {
                eprintln!("rfsd: NV control {c:#x} for {}: done", id.unwrap_or(0));
                self.status(f.seq, proto::OK, id.unwrap_or(0))
            }
            (c, _) => {
                eprintln!(
                    "rfsd: unknown command {c:#x}, sequence {}, {} bytes",
                    f.seq,
                    f.payload.len()
                );
                Ok(())
            }
        }
    }

    fn status(&mut self, seq: u16, st: u32, id: u32) -> io::Result<()> {
        self.port.send(&proto::status(seq, st, id, None))
    }

    fn open(&mut self, f: &Frame, id: u32) -> io::Result<()> {
        let raw = f
            .payload
            .get(proto::PATH_AT..)
            .unwrap_or_default()
            .iter()
            .take(proto::PATH_LEN)
            .take_while(|&&c| c != 0);
        // Latin-1: every byte is the character of the same number.
        let path: String = raw.map(|&c| char::from(c)).collect();
        let flags = u32_at(f.payload, proto::FLAGS_AT).unwrap_or(proto::DEFAULT_FLAGS);
        let Some(t) = self.store.map(id, &path) else {
            eprintln!("rfsd: OPEN {id} {path:?}: refused");
            return self.status(f.seq, proto::BAD_PATH, id);
        };
        let opened = (|| {
            if t.writable && !t.path.exists() {
                if flags & proto::O_CREAT == 0 {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                if let Some(dir) = t.path.parent() {
                    fs::create_dir_all(dir)?;
                }
            }
            let file = OpenOptions::new()
                .read(true)
                .write(t.writable)
                .create(t.writable)
                .truncate(false)
                .open(&t.path)?;
            let size = file.metadata()?.len();
            Ok((file, size))
        })();
        match opened {
            Ok((file, size)) => {
                eprintln!(
                    "rfsd: OPEN {id} {path:?} flags {flags:#x}: {}",
                    t.path.display()
                );
                self.files.insert(
                    id,
                    Open {
                        file,
                        path: t.path,
                        writable: t.writable,
                        seq: f.seq,
                        op: Op::Idle,
                        left: 0,
                    },
                );
                let size = u32::try_from(size).unwrap_or(u32::MAX);
                self.port
                    .send(&proto::status(f.seq, proto::OK, id, Some(size)))
            }
            Err(e) => {
                eprintln!("rfsd: OPEN {id} {path:?}: {}: {e}", t.path.display());
                self.status(f.seq, proto::BAD_PATH, id)
            }
        }
    }

    fn io(&mut self, f: &Frame, id: u32) -> io::Result<()> {
        let (Some(offset), Some(size), Some(op)) = (
            u32_at(f.payload, 4).map(|o| o as i32),
            u32_at(f.payload, 8),
            u32_at(f.payload, 12),
        ) else {
            eprintln!("rfsd: IO {id}: short request");
            return self.status(f.seq, proto::BAD_ID, id);
        };
        // The NV files may be read or written without an OPEN.
        if !self.files.contains_key(&id)
            && let Some(name) = nv_name(id)
        {
            let t = self.store.nv(name);
            match OpenOptions::new().read(true).write(true).open(&t.path) {
                Ok(file) => {
                    self.files.insert(
                        id,
                        Open {
                            file,
                            path: t.path,
                            writable: true,
                            seq: f.seq,
                            op: Op::Idle,
                            left: 0,
                        },
                    );
                }
                Err(e) => eprintln!("rfsd: NV {id}: {}: {e}", t.path.display()),
            }
        }
        let Some(o) = self.files.get_mut(&id) else {
            eprintln!("rfsd: IO {id}: not open");
            return self.status(f.seq, proto::BAD_ID, id);
        };
        let what = match op {
            proto::OP_READ => "read",
            proto::OP_WRITE => "write",
            _ => "?",
        };
        eprintln!(
            "rfsd: IO {id} {what} {size} bytes at {offset}: {}",
            o.path.display()
        );
        o.seq = f.seq;
        o.op = Op::Idle;
        let seek = match offset {
            -1 => Ok(0),
            o_ if o_ >= 0 => o.file.seek(SeekFrom::Start(o_ as u64)),
            _ => Err(io::Error::from(io::ErrorKind::InvalidInput)),
        };
        if let Err(e) = seek {
            eprintln!("rfsd: IO {id}: offset {offset}: {e}");
            return self.status(f.seq, proto::IO_ERROR, id);
        }
        match op {
            proto::OP_READ | proto::OP_WRITE if size == 0 => self.status(f.seq, proto::OK, id),
            proto::OP_READ => {
                o.op = Op::Read;
                o.left = size;
                self.read_piece(id)
            }
            proto::OP_WRITE if !o.writable => {
                eprintln!("rfsd: IO {id}: refused, read-only");
                self.status(f.seq, proto::NOT_ALLOWED, id)
            }
            proto::OP_WRITE => {
                o.op = Op::Write;
                o.left = size;
                self.ask_piece(id)
            }
            _ => self.status(f.seq, proto::BAD_ID, id),
        }
    }

    /// Sends the next piece of a read, or EOF when the file ends first.
    fn read_piece(&mut self, id: u32) -> io::Result<()> {
        let o = self.files.get_mut(&id).expect("open");
        let mut data = Vec::with_capacity(proto::CHUNK);
        let got = o.file.stream_position().and_then(|at| {
            let n = (o.left as usize).min(proto::CHUNK) as u64;
            (&mut o.file).take(n).read_to_end(&mut data).map(|_| at)
        });
        let seq = o.seq;
        match got {
            Ok(_) if data.is_empty() => {
                o.op = Op::Idle;
                self.status(seq, proto::EOF, id)
            }
            Ok(at) => {
                o.left -= data.len() as u32;
                let at = u32::try_from(at).unwrap_or(u32::MAX);
                self.port.send(&proto::read_data(seq, id, at, &data))
            }
            Err(e) => {
                eprintln!("rfsd: read {id}: {e}");
                o.op = Op::Idle;
                self.status(seq, proto::IO_ERROR, id)
            }
        }
    }

    /// Asks the modem for the next piece of a write.
    fn ask_piece(&mut self, id: u32) -> io::Result<()> {
        let o = self.files.get_mut(&id).expect("open");
        match o.file.stream_position() {
            Ok(at) => {
                let at = u32::try_from(at).unwrap_or(u32::MAX);
                let n = o.left.min(proto::CHUNK as u32);
                let seq = o.seq;
                self.port.send(&proto::write_request(seq, id, at, n))
            }
            Err(e) => {
                eprintln!("rfsd: write {id}: {e}");
                o.op = Op::Idle;
                let seq = o.seq;
                self.status(seq, proto::IO_ERROR, id)
            }
        }
    }

    /// The modem's ack of a piece we read: {u32 status, u32 id}.
    fn read_ack(&mut self, f: &Frame) -> io::Result<()> {
        let (st, id) = (u32_at(f.payload, 0), u32_at(f.payload, 4));
        let (Some(st), Some(id)) = (st, id) else {
            return Ok(());
        };
        let Some(o) = self.files.get_mut(&id).filter(|o| o.op == Op::Read) else {
            return self.status(f.seq, proto::BAD_ID, id);
        };
        if st != proto::OK {
            eprintln!("rfsd: read {id}: the modem answered {st}");
            o.op = Op::Idle;
            return Ok(());
        }
        if o.left > 0 {
            return self.read_piece(id);
        }
        o.op = Op::Idle;
        let seq = o.seq;
        self.status(seq, proto::OK, id)
    }

    /// A piece of the modem's write: {u32 status, u32 id, u32 n, data[n]}.
    fn write_piece(&mut self, f: &Frame) -> io::Result<()> {
        let p = f.payload;
        let (Some(st), Some(id), Some(n)) = (u32_at(p, 0), u32_at(p, 4), u32_at(p, 8)) else {
            return Ok(());
        };
        let Some(o) = self.files.get_mut(&id).filter(|o| o.op == Op::Write) else {
            return self.status(f.seq, proto::BAD_ID, id);
        };
        if st != proto::OK {
            eprintln!("rfsd: write {id}: the modem answered {st}");
            o.op = Op::Idle;
            return Ok(());
        }
        let data = &p[12..p.len().min(12 + n as usize)];
        let seq = o.seq;
        if let Err(e) = o.file.write_all(data) {
            eprintln!("rfsd: write {id}: {}: {e}", o.path.display());
            o.op = Op::Idle;
            return self.status(seq, proto::IO_ERROR, id);
        }
        o.left = o.left.saturating_sub(data.len() as u32);
        if o.left > 0 && !data.is_empty() {
            return self.ask_piece(id);
        }
        o.op = Op::Idle;
        let synced = o.file.sync_data();
        eprintln!(
            "rfsd: write {id} done: {}{}",
            o.path.display(),
            synced
                .as_ref()
                .err()
                .map(|e| format!(", sync: {e}"))
                .unwrap_or_default()
        );
        let st = if synced.is_ok() {
            proto::OK
        } else {
            proto::IO_ERROR
        };
        self.status(seq, st, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::store;
    use crate::proto::*;

    #[derive(Default)]
    struct Sent(Vec<Vec<u8>>);

    impl Port for &mut Sent {
        fn send(&mut self, frame: &[u8]) -> io::Result<()> {
            self.0.push(frame.to_vec());
            Ok(())
        }
    }

    fn hdr(cmd: u16, seq: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = cmd.to_le_bytes().to_vec();
        f.extend_from_slice(&seq.to_le_bytes());
        f.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        f.extend_from_slice(payload);
        f
    }

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn open_frame(seq: u16, id: u32, path: &str, flags: Option<u32>) -> Vec<u8> {
        let mut p = words(&[id, 0]);
        let mut name = path.as_bytes().to_vec();
        name.resize(PATH_LEN, 0);
        p.extend_from_slice(&name);
        if let Some(fl) = flags {
            p.extend_from_slice(&fl.to_le_bytes());
        }
        hdr(OPEN, seq, &p)
    }

    /// (command, sequence, first words) of a sent frame.
    fn sent(f: &[u8], n: usize) -> (u16, u16, Vec<u32>) {
        let p = parse(f).unwrap();
        let mut w = vec![];
        for i in 0..n {
            w.extend(u32_at(f, HEADER + 4 * i));
        }
        (p.cmd, p.seq, w)
    }

    #[test]
    fn write_then_read_a_new_efs_file() {
        let (d, s) = store("rw");
        let mut out = Sent::default();
        let mut srv = Server::new(&mut out, s);
        srv.handle(&open_frame(1, 20, "dir/new.bin", Some(0x42)))
            .unwrap();
        srv.handle(&hdr(IO, 2, &words(&[20, 0, 3000, OP_WRITE])))
            .unwrap();
        let first: Vec<u8> = (0..2012u32).map(|i| i as u8).collect();
        let mut piece = words(&[OK, 20, 2012]);
        piece.extend_from_slice(&first);
        srv.handle(&hdr(WRITE, 2, &piece)).unwrap();
        let mut piece = words(&[OK, 20, 988]);
        piece.extend(std::iter::repeat_n(7u8, 988));
        srv.handle(&hdr(WRITE, 2, &piece)).unwrap();
        // A read from the start: two pieces, each acked, then the status.
        srv.handle(&hdr(IO, 3, &words(&[20, 0, 3000, OP_READ])))
            .unwrap();
        srv.handle(&hdr(READ, 3, &words(&[OK, 20]))).unwrap();
        srv.handle(&hdr(READ, 3, &words(&[OK, 20]))).unwrap();
        // Past the end: EOF.
        srv.handle(&hdr(IO, 4, &words(&[20, u32::MAX, 10, OP_READ])))
            .unwrap();
        drop(srv);

        let file = fs::read(d.join("state/efs/dir/new.bin")).unwrap();
        assert_eq!(file.len(), 3000);
        assert_eq!(&file[..2012], &first[..]);
        let s: Vec<_> = out.0.iter().map(|f| sent(f, 3)).collect();
        assert_eq!(s[0], (STATUS, 1, vec![OK, 20, 0]));
        assert_eq!(s[1], (WRITE, 2, vec![20, 0, 2012]));
        assert_eq!(s[2], (WRITE, 2, vec![20, 2012, 988]));
        assert_eq!((s[3].0, s[3].1), (STATUS, 2));
        assert_eq!(s[3].2[..2], [OK, 20]);
        assert_eq!(s[4], (READ, 3, vec![20, 0, 2012]));
        assert_eq!(&out.0[4][HEADER + 12..], &first[..]);
        assert_eq!(s[5], (READ, 3, vec![20, 2012, 988]));
        assert_eq!(s[6].0, STATUS);
        assert_eq!(s[6].2[..2], [OK, 20]);
        assert_eq!(s[7].2[..2], [EOF, 20]);
        assert_eq!(out.0.len(), 8);
    }

    #[test]
    fn refusals() {
        let (_d, s) = store("refuse");
        let mut out = Sent::default();
        let mut srv = Server::new(&mut out, s);
        // Missing without O_CREAT; outside; a write to the images; not open.
        srv.handle(&open_frame(1, 20, "missing", Some(2))).unwrap();
        srv.handle(&open_frame(2, 21, "../x", None)).unwrap();
        srv.handle(&open_frame(3, 22, "/m/confpack/cfg.db", None))
            .unwrap();
        srv.handle(&hdr(IO, 4, &words(&[22, 0, 1, OP_WRITE])))
            .unwrap();
        srv.handle(&hdr(IO, 5, &words(&[99, 0, 1, OP_READ])))
            .unwrap();
        srv.handle(&hdr(WRITE, 6, &words(&[OK, 22, 0]))).unwrap();
        drop(srv);
        let s: Vec<_> = out.0.iter().map(|f| sent(f, 2)).collect();
        assert_eq!(s[0], (STATUS, 1, vec![BAD_PATH, 20]));
        assert_eq!(s[1], (STATUS, 2, vec![BAD_PATH, 21]));
        assert_eq!(s[2], (STATUS, 3, vec![OK, 22]));
        assert_eq!(u32_at(&out.0[2], HEADER + 8), Some(3));
        assert_eq!(s[3], (STATUS, 4, vec![NOT_ALLOWED, 22]));
        assert_eq!(s[4], (STATUS, 5, vec![BAD_ID, 99]));
        assert_eq!(s[5], (STATUS, 6, vec![BAD_ID, 22]));
    }

    #[test]
    fn nv_without_open_and_nv_control() {
        let (d, s) = store("nv");
        let mut out = Sent::default();
        let mut srv = Server::new(&mut out, s);
        srv.handle(&hdr(0x101, 1, &words(&[3]))).unwrap();
        srv.handle(&hdr(IO, 2, &words(&[3, 0, 4, OP_WRITE])))
            .unwrap();
        let mut piece = words(&[OK, 3, 4]);
        piece.extend_from_slice(b"PROT");
        srv.handle(&hdr(WRITE, 2, &piece)).unwrap();
        drop(srv);
        // Written over the start of the copy; the stock efs is untouched.
        assert_eq!(
            fs::read(d.join("state/nv/nv_protected.bin")).unwrap(),
            b"PROTected"
        );
        assert_eq!(
            fs::read(d.join("stock/nv_protected.bin")).unwrap(),
            b"protected"
        );
        let s: Vec<_> = out.0.iter().map(|f| sent(f, 2)).collect();
        assert_eq!(s[0], (STATUS, 1, vec![OK, 3]));
        assert_eq!(s[1], (WRITE, 2, vec![3, 0]));
        assert_eq!(s[2], (STATUS, 2, vec![OK, 3]));
    }
}
