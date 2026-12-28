// SPDX-License-Identifier: GPL-3.0-or-later
//! Google's USF, the sensor framework on the Pixel 6's always-on compute
//! (AoC), over the kernel's rpmsg char device for the AoC's
//! `com.google.usf` service.
//!
//! The protocol is the one Nura's `oriole_usf.py` (pixel6-mainline, GPL-3.0-
//! or-later) reverse engineered from the stock `libusf.so`; this module is
//! derived from it and carries its license. The rest of steinerd is MIT.
//!
//! Every rpmsg message starts with a little-endian u32: a channel (bit 31 =
//! non-wake-up), as Google's `aoc_channel_dev` adds it in the kernel.
//! Channel 0 carries control messages `{i32 0, i32 cmd, i32 channel}` that
//! open and close a client's channel. On the client's channel, each message
//! is one FlatBuffer:
//!
//! ```text
//! UsfMsg      { 0 type: u32, 1 payload: [u8] }
//!               type 1 request, 2 response, 3 fragment, 5 event, 9 samples
//! UsfMsgReq   { 0 req_type: i32, 1 req_id: i32, 2 server: i32, 3 payload: [u8] }
//! UsfMsgResp  { 0 req_type: i32, 1 req_id: i32, 2 status: i32, 3 payload: [u8] }
//! UsfMsgFrag  { 0 1, 1 total_len: i32, 2 offset: i32, 3 chunk: [u8] }
//! ```
//!
//! A UsfMsg longer than an rpmsg message travels as fragments of itself.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_io::{Async, Timer};
use futures_lite::{AsyncReadExt, AsyncWriteExt, future};

/// The rpmsg char device the boot image's udev rule names.
pub const DEVICE: &str = "/dev/aoc-usf";
/// Where the boot image's tail describes the registry, under the running
/// kernel's modules.
const TAIL_FILE: &str = "steinerd/usf/registry";

const SENSOR_MGR_UUID: [u8; 16] =
    *b"\x6b\x31\xcb\xf0\x74\x4a\x14\xa1\xd4\xe8\xae\x8a\x3e\x09\xfc\x4d";
const REGISTRY_UUID: [u8; 16] =
    *b"\xd7\x6a\x14\xcc\x26\x4d\xee\xa1\xc6\x40\x6f\x8b\x46\x16\x82\xc0";
const DISPLAY_INFO_UUID: [u8; 16] =
    *b"\xa8\x8e\xc6\x24\x10\x40\x2a\xed\xca\xb9\xa5\xaa\xd6\xa2\xee\xd2";

const MSG_REQ: u32 = 1;
const MSG_RESP: u32 = 2;
const MSG_FRAG: u32 = 3;
const MSG_SAMPLE: u32 = 9;

/// The client's channel on the queue.
const CHANNEL: u32 = 2;
const CMD_OPEN: i32 = 0;
const CMD_CLOSE: i32 = 1;

/// A UsfMsg up to this size goes whole; a longer one in fragments.
const MAX_MSG: usize = 1000;
const FRAG_CHUNK: usize = 768;
/// The AoC's largest rpmsg payload is 1016 bytes.
const READ_SIZE: usize = 1024;

const REQ_GET_SERVER: i32 = 3;
const REQ_SENSOR_INFO: i32 = 4;
const REQ_SENSOR_LIST: i32 = 5;
const REQ_START_SAMPLING: i32 = 8;
const REQ_STOP_SAMPLING: i32 = 9;
const REQ_REGISTRY_LOAD_SCRIPT: i32 = 0x18;
const REQ_DISPLAY_INFO: i32 = 1001;

const MODE_CONTINUOUS: i32 = 1;
const MODE_ON_CHANGE: i32 = 2;

/// How long the AoC gets to answer a request, and a registry script.
const ANSWER: Duration = Duration::from_secs(5);
const SCRIPT_ANSWER: Duration = Duration::from_secs(8);

/// Sensor types, USF's own numbers (not Android's).
pub mod kind {
    pub const ACCEL: u32 = 1;
    pub const GYRO: u32 = 2;
    pub const PROXIMITY: u32 = 3;
    pub const PRESSURE: u32 = 4;
    pub const LIGHT: u32 = 9;
    pub const DOUBLE_TWIST: u32 = 18;
    pub const ROTATION_VECTOR: u32 = 27;
    pub const SIGNIFICANT_MOTION: u32 = 28;
    pub const STEP_COUNTER: u32 = 30;
    pub const AUTO_BRIGHTNESS: u32 = 48;
    pub const QUICK_PICKUP: u32 = 52;
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Timeout(i32),
    /// The AoC answered a request with a non-zero status.
    Status(i32, i32),
    Malformed(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => e.fmt(f),
            Error::Timeout(req) => write!(f, "no answer to request {req}"),
            Error::Status(req, st) => write!(f, "request {req} failed with status {st}"),
            Error::Malformed(what) => write!(f, "malformed {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// What the boot image's tail says about the sensor registry: the board's
/// CDT and MLB numbers, which the stock HAL reads from the bootloader's
/// device tree, and the stock registry scripts in the order they load:
/// the vendor's, then the phone's own factory calibration, which a phone
/// may lack.
#[derive(Debug, PartialEq)]
pub struct Registry {
    pub cdt: i32,
    pub mlb: i32,
    pub scripts: Vec<Script>,
}

#[derive(Debug, PartialEq)]
pub struct Script {
    pub path: PathBuf,
    /// Skipped where it is missing.
    pub optional: bool,
}

impl Registry {
    /// The tail's registry, or `None` where the phone has no USF.
    pub fn load() -> Option<Self> {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
        let path = Path::new("/usr/lib/modules")
            .join(release.trim())
            .join(TAIL_FILE);
        let text = fs::read_to_string(&path).ok()?;
        match Self::parse(&text, path.parent()?) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("steinerd: {}: {e}", path.display());
                None
            }
        }
    }

    /// `cdt N`, `mlb N`, `script FILE` and `calibration FILE` lines; FILE is
    /// relative to `dir`, and a calibration may be missing.
    fn parse(text: &str, dir: &Path) -> Result<Self, String> {
        let mut r = Registry {
            cdt: 0,
            mlb: -1,
            scripts: Vec::new(),
        };
        let mut cdt = false;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("{line:?}: no value"))?;
            let value = value.trim();
            let number = || {
                let n = match value.strip_prefix("0x") {
                    Some(hex) => i64::from_str_radix(hex, 16),
                    None => value.parse(),
                };
                n.ok()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| format!("{value:?} is not a number"))
            };
            match key {
                "cdt" => {
                    r.cdt = number()?;
                    cdt = true;
                }
                "mlb" => r.mlb = number()?,
                "script" | "calibration" => r.scripts.push(Script {
                    path: dir.join(value),
                    optional: key == "calibration",
                }),
                _ => return Err(format!("{key:?}: not cdt, mlb, script or calibration")),
            }
        }
        if !cdt {
            return Err("no cdt".into());
        }
        Ok(r)
    }
}

/// One sensor as the AoC describes it.
#[derive(Clone, Debug)]
pub struct Info {
    pub id: u32,
    pub name: String,
    pub kind: u32,
    /// Its slowest sample period, in ns.
    pub max_period_ns: i64,
    pub max_range: f32,
}

impl Info {
    /// Whether it reports on change rather than at a rate: the event
    /// sensors, which have no period, and the light, proximity and step
    /// counter, which have one but report as they change. Starting one on
    /// change also keeps a one-shot sensor armed after it fires.
    pub fn on_change(&self) -> bool {
        self.max_period_ns == 0
            || matches!(
                self.kind,
                kind::LIGHT | kind::PROXIMITY | kind::STEP_COUNTER
            )
    }
}

/// The panel state the AoC's display-synced sensors need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayState {
    pub brightness: u32,
    /// 0 off, 1 on (USF DISP_OFF / DISP_ON).
    pub status: u8,
    pub refresh_rate: u32,
}

/// One reading of a sensor.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub handle: u32,
    pub kind: u32,
    /// In ns.
    pub timestamp: u64,
    /// The values as the sensor packs them: f32s, or the step counter's
    /// u64.
    pub data: Vec<u8>,
}

impl Sample {
    pub fn floats(&self) -> Vec<f32> {
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|v| f32::from_le_bytes(*v))
            .collect()
    }

    pub fn u64(&self) -> Option<u64> {
        Some(u64::from_le_bytes(self.data.get(..8)?.try_into().ok()?))
    }
}

/// One client of the AoC's sensor framework.
pub struct Hub {
    file: Async<File>,
    req_id: Cell<i32>,
    /// Sample messages that came in while a request waited.
    pending: RefCell<VecDeque<Vec<u8>>>,
    /// The fragments so far of a long message.
    frag: RefCell<Option<Vec<u8>>>,
    /// Handle of the display info server, once asked for.
    display: Cell<Option<i32>>,
}

impl Hub {
    /// Opens the device and the client's channel.
    pub async fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        let hub = Self {
            file: Async::new(file)?,
            req_id: Cell::new(1),
            pending: RefCell::default(),
            frag: RefCell::default(),
            display: Cell::new(None),
        };
        hub.write_raw(&control(CMD_OPEN)).await?;
        Ok(hub)
    }

    async fn write_raw(&self, msg: &[u8]) -> io::Result<()> {
        // One write is one rpmsg message.
        let n = (&self.file).write(msg).await?;
        if n != msg.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short write"));
        }
        Ok(())
    }

    async fn write(&self, msg: &[u8]) -> io::Result<()> {
        self.write_raw(&[&CHANNEL.to_le_bytes()[..], msg].concat())
            .await
    }

    async fn send(&self, msg: &[u8]) -> io::Result<()> {
        if msg.len() <= MAX_MSG {
            return self.write(msg).await;
        }
        for (i, chunk) in msg.chunks(FRAG_CHUNK).enumerate() {
            let frag = Builder::new()
                .i32(0, 1)
                .i32(1, msg.len() as i32)
                .i32(2, (i * FRAG_CHUNK) as i32)
                .bytes(3, chunk)
                .finish();
            let wrapped = Builder::new().u32(0, MSG_FRAG).bytes(1, &frag).finish();
            self.write(&wrapped).await?;
        }
        Ok(())
    }

    /// The next whole UsfMsg on the client's channel.
    async fn recv(&self) -> Result<Vec<u8>, Error> {
        let mut buf = vec![0; READ_SIZE];
        loop {
            let n = (&self.file).read(&mut buf).await?;
            if n == 0 {
                return Err(Error::Io(io::ErrorKind::UnexpectedEof.into()));
            }
            let Some(msg) = buf[..n].get(4..) else {
                continue;
            };
            let channel = u32::from_le_bytes(buf[..4].try_into().unwrap()) & 0x7fff_ffff;
            if channel != CHANNEL {
                continue;
            }
            if let Some(whole) = self.reassemble(msg) {
                return Ok(whole);
            }
        }
    }

    /// A whole message, or `None` while fragments of one are still due.
    fn reassemble(&self, msg: &[u8]) -> Option<Vec<u8>> {
        let m = Table::root(msg)?;
        if m.u32(0) != Some(MSG_FRAG) {
            return Some(msg.to_vec());
        }
        let f = Table::root(m.bytes(1)?)?;
        let (total, offset, chunk) = (f.i32(1)?, f.i32(2).unwrap_or(0), f.bytes(3)?);
        let mut frag = self.frag.borrow_mut();
        if offset == 0 {
            *frag = Some(Vec::new());
        }
        match frag.as_mut() {
            // A lost piece drops the message.
            Some(so_far) if so_far.len() == offset as usize => so_far.extend_from_slice(chunk),
            _ => {
                *frag = None;
                return None;
            }
        }
        if frag.as_ref()?.len() >= total.max(0) as usize {
            let mut whole = frag.take()?;
            whole.truncate(total as usize);
            return Some(whole);
        }
        None
    }

    /// One request: its status and the answer's payload.
    async fn request(
        &self,
        req_type: i32,
        server: i32,
        payload: Option<&[u8]>,
        wait: Duration,
    ) -> Result<(i32, Option<Vec<u8>>), Error> {
        let id = self.req_id.get().wrapping_add(1) & 0x7fff_ffff;
        self.req_id.set(id);
        let mut req = Builder::new().i32(0, req_type).i32(1, id).i32(2, server);
        if let Some(p) = payload {
            req = req.bytes(3, p);
        }
        let msg = Builder::new()
            .u32(0, MSG_REQ)
            .bytes(1, &req.finish())
            .finish();
        self.send(&msg).await?;
        let answer = async {
            loop {
                let d = self.recv().await?;
                let Some(m) = Table::root(&d) else { continue };
                match m.u32(0) {
                    Some(MSG_RESP) => {}
                    Some(MSG_SAMPLE) => {
                        self.pending.borrow_mut().push_back(d);
                        continue;
                    }
                    _ => continue,
                }
                let Some(r) = m.bytes(1).and_then(Table::root) else {
                    continue;
                };
                if r.i32(1) != Some(id) {
                    continue;
                }
                return Ok((r.i32(2).unwrap_or(0), r.bytes(3).map(<[u8]>::to_vec)));
            }
        };
        let timer = async {
            Timer::after(wait).await;
            Err(Error::Timeout(req_type))
        };
        future::or(answer, timer).await
    }

    /// A request that must succeed and answer with a payload.
    async fn ask(
        &self,
        req_type: i32,
        server: i32,
        payload: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        match self.request(req_type, server, payload, ANSWER).await? {
            (0, Some(p)) => Ok(p),
            (0, None) => Err(Error::Malformed("answer without a payload")),
            (st, _) => Err(Error::Status(req_type, st)),
        }
    }

    async fn display_handle(&self) -> Result<i32, Error> {
        if let Some(handle) = self.display.get() {
            return Ok(handle);
        }
        let handle = self.server(&DISPLAY_INFO_UUID).await?;
        self.display.set(Some(handle));
        Ok(handle)
    }

    /// Reports the panel state to the AoC's display info server.  The
    /// TMD3719 under-display ambient light and proximity sensors time their
    /// conversions to the panel and send nothing until this is known.
    pub async fn report_display(&self, state: &DisplayState) -> Result<(), Error> {
        let handle = self.display_handle().await?;
        let mut payload = Builder::new();
        if state.brightness != 0 {
            payload = payload.u32(0, state.brightness);
        }
        if state.status != 0 {
            payload = payload.u8(1, state.status);
        }
        if state.refresh_rate != 0 {
            payload = payload.u32(2, state.refresh_rate);
        }
        let payload = payload.u32(6, 120).finish();
        match self
            .request(REQ_DISPLAY_INFO, handle, Some(&payload), ANSWER)
            .await?
        {
            (0, _) => Ok(()),
            (status, _) => Err(Error::Status(REQ_DISPLAY_INFO, status)),
        }
    }

    async fn server(&self, uuid: &[u8; 16]) -> Result<i32, Error> {
        let p = Builder::new().bytes(0, uuid).finish();
        let answer = self.ask(REQ_GET_SERVER, 1, Some(&p)).await?;
        Table::root(&answer)
            .and_then(|t| t.i32(0))
            .ok_or(Error::Malformed("server handle"))
    }

    /// Loads the stock registry scripts, then marks the registry loaded,
    /// which starts the sensor drivers.
    pub async fn load_registry(&self, registry: &Registry) -> Result<(), Error> {
        let server = self.server(&REGISTRY_UUID).await?;
        let mut scripts = Vec::new();
        for s in &registry.scripts {
            match fs::read(&s.path) {
                Ok(text) => scripts.push(text),
                Err(e) if s.optional && e.kind() == io::ErrorKind::NotFound => {
                    eprintln!("steinerd: no {}", s.path.display());
                }
                Err(e) => {
                    let what = format!("{}: {e}", s.path.display());
                    return Err(Error::Io(io::Error::new(e.kind(), what)));
                }
            }
        }
        scripts.push(b"+/\nloaded=1\n".to_vec());
        for mut text in scripts {
            text.push(0);
            let p = Builder::new()
                .bytes(0, &text)
                .i32(1, registry.cdt)
                .i32(2, registry.mlb)
                .finish();
            let (st, _) = self
                .request(REQ_REGISTRY_LOAD_SCRIPT, server, Some(&p), SCRIPT_ANSWER)
                .await?;
            if st != 0 {
                return Err(Error::Status(REQ_REGISTRY_LOAD_SCRIPT, st));
            }
        }
        Ok(())
    }

    pub async fn sensors(&self) -> Result<Vec<u32>, Error> {
        let server = self.server(&SENSOR_MGR_UUID).await?;
        let answer = self.ask(REQ_SENSOR_LIST, server, None).await?;
        Table::root(&answer)
            .and_then(|t| t.u32_vector(0))
            .ok_or(Error::Malformed("sensor list"))
    }

    pub async fn info(&self, id: u32) -> Result<Info, Error> {
        let answer = self.ask(REQ_SENSOR_INFO, id as i32, None).await?;
        let t = Table::root(&answer).ok_or(Error::Malformed("sensor info"))?;
        Ok(Info {
            id,
            name: t.string(0).unwrap_or_default(),
            kind: t.u32(1).ok_or(Error::Malformed("sensor type"))?,
            max_range: t.f32(2).unwrap_or(0.0),
            max_period_ns: t.i64(6).unwrap_or(0),
        })
    }

    /// Starts a sensor: every `period_ns`, or on every change with `None`.
    /// Returns the handle its samples carry.
    pub async fn start(&self, id: u32, period_ns: Option<i64>) -> Result<u32, Error> {
        let mode = if period_ns.is_some() {
            MODE_CONTINUOUS
        } else {
            MODE_ON_CHANGE
        };
        let p = Builder::new()
            .i32(0, mode)
            .i64(1, period_ns.unwrap_or(0))
            .i64(2, 0)
            .finish();
        let answer = self.ask(REQ_START_SAMPLING, id as i32, Some(&p)).await?;
        Table::root(&answer)
            .and_then(|t| t.u32(0))
            .ok_or(Error::Malformed("sampling handle"))
    }

    pub async fn stop(&self, id: u32, handle: u32) -> Result<(), Error> {
        let p = Builder::new().i32(0, handle as i32).finish();
        match self
            .request(REQ_STOP_SAMPLING, id as i32, Some(&p), ANSWER)
            .await?
        {
            (0, _) => Ok(()),
            (st, _) => Err(Error::Status(REQ_STOP_SAMPLING, st)),
        }
    }

    /// The samples of the next message; none for a message of another kind.
    pub async fn samples(&self) -> Result<Vec<Sample>, Error> {
        let next = self.pending.borrow_mut().pop_front();
        let d = match next {
            Some(d) => d,
            None => self.recv().await?,
        };
        Ok(Table::root(&d)
            .filter(|m| m.u32(0) == Some(MSG_SAMPLE))
            .and_then(|m| m.bytes(1).map(parse_samples))
            .unwrap_or_default())
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // Best effort: the AoC forgets the channel when it stops anyway.
        let _ = self.file.get_ref().write(&control(CMD_CLOSE));
    }
}

fn control(cmd: i32) -> Vec<u8> {
    [0, cmd, CHANNEL as i32]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

/// The top byte of a sample's timestamp carries flags.
const TIMESTAMP_MASK: u64 = (1 << 56) - 1;

/// A sample event: u32 1, u32 0, u32 handle, u16 type, u8 count, u8 value
/// bytes per sample, then per sample a u64 timestamp and the values.
fn parse_samples(p: &[u8]) -> Vec<Sample> {
    let (Some(head), Some(shape)) = (p.get(8..12), p.get(12..16)) else {
        return Vec::new();
    };
    let handle = u32::from_le_bytes(head.try_into().unwrap());
    let kind = u32::from(u16::from_le_bytes([shape[0], shape[1]]));
    let (count, size) = (usize::from(shape[2]), usize::from(shape[3]));
    p[16..]
        .chunks_exact(8 + size)
        .take(count)
        .map(|s| Sample {
            handle,
            kind,
            timestamp: u64::from_le_bytes(s[..8].try_into().unwrap()) & TIMESTAMP_MASK,
            data: s[8..].to_vec(),
        })
        .collect()
}

// ---- FlatBuffers: as much as USF uses ----

enum Field<'a> {
    Scalar(Vec<u8>),
    Bytes(&'a [u8]),
}

/// Builds one table: the root offset, the vtable, the table, then its
/// vectors.
struct Builder<'a> {
    fields: Vec<(u16, Field<'a>)>,
}

impl<'a> Builder<'a> {
    fn new() -> Self {
        Self { fields: Vec::new() }
    }

    fn scalar(mut self, slot: u16, bytes: &[u8]) -> Self {
        self.fields.push((slot, Field::Scalar(bytes.to_vec())));
        self
    }

    fn i32(self, slot: u16, v: i32) -> Self {
        self.scalar(slot, &v.to_le_bytes())
    }

    fn u32(self, slot: u16, v: u32) -> Self {
        self.scalar(slot, &v.to_le_bytes())
    }

    fn u8(self, slot: u16, v: u8) -> Self {
        self.scalar(slot, &[v])
    }

    fn i64(self, slot: u16, v: i64) -> Self {
        self.scalar(slot, &v.to_le_bytes())
    }

    fn bytes(mut self, slot: u16, v: &'a [u8]) -> Self {
        self.fields.push((slot, Field::Bytes(v)));
        self
    }

    fn finish(mut self) -> Vec<u8> {
        self.fields.sort_by_key(|(slot, _)| *slot);
        let slots = self.fields.last().map_or(0, |(s, _)| usize::from(*s) + 1);
        let vt_size = 4 + 2 * slots;
        let mut table_pos = 4 + vt_size;
        table_pos += (8 - table_pos % 8) % 8;
        let mut inline = Vec::new();
        let mut offsets = vec![0u16; slots];
        let mut vectors = Vec::new();
        for (slot, field) in &self.fields {
            let size = match field {
                Field::Scalar(b) => b.len(),
                Field::Bytes(_) => 4,
            };
            let pad = (size - (table_pos + 4 + inline.len()) % size) % size;
            inline.resize(inline.len() + pad, 0);
            offsets[usize::from(*slot)] = (4 + inline.len()) as u16;
            match field {
                Field::Scalar(b) => inline.extend_from_slice(b),
                Field::Bytes(v) => {
                    vectors.push((inline.len(), *v));
                    inline.extend_from_slice(&[0; 4]);
                }
            }
        }
        let table_size = 4 + inline.len();
        let mut buf = vec![0; table_pos + table_size];
        buf[..4].copy_from_slice(&(table_pos as u32).to_le_bytes());
        buf[4..6].copy_from_slice(&(vt_size as u16).to_le_bytes());
        buf[6..8].copy_from_slice(&(table_size as u16).to_le_bytes());
        for (i, o) in offsets.iter().enumerate() {
            buf[8 + 2 * i..10 + 2 * i].copy_from_slice(&o.to_le_bytes());
        }
        buf[table_pos..table_pos + 4].copy_from_slice(&((table_pos - 4) as i32).to_le_bytes());
        buf[table_pos + 4..].copy_from_slice(&inline);
        for (at, v) in vectors {
            buf.resize(buf.len().next_multiple_of(4), 0);
            let field = table_pos + 4 + at;
            let rel = (buf.len() - field) as u32;
            buf[field..field + 4].copy_from_slice(&rel.to_le_bytes());
            buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
            buf.extend_from_slice(v);
        }
        buf.resize(buf.len().next_multiple_of(4), 0);
        buf
    }
}

/// Reads one table, checking every offset against the buffer.
struct Table<'a> {
    buf: &'a [u8],
    pos: usize,
    vtable: usize,
    vt_size: usize,
}

fn le32(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        buf.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le16(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        buf.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

impl<'a> Table<'a> {
    fn root(buf: &'a [u8]) -> Option<Self> {
        let pos = le32(buf, 0)? as usize;
        let back = i64::from(le32(buf, pos)? as i32);
        let vtable = usize::try_from(pos as i64 - back).ok()?;
        let vt_size = usize::from(le16(buf, vtable)?);
        Some(Self {
            buf,
            pos,
            vtable,
            vt_size,
        })
    }

    /// Where a field sits, if it is present.
    fn at(&self, slot: usize) -> Option<usize> {
        let o = 4 + 2 * slot;
        if o + 2 > self.vt_size {
            return None;
        }
        match le16(self.buf, self.vtable + o)? {
            0 => None,
            off => Some(self.pos + usize::from(off)),
        }
    }

    fn u32(&self, slot: usize) -> Option<u32> {
        le32(self.buf, self.at(slot)?)
    }

    fn i32(&self, slot: usize) -> Option<i32> {
        self.u32(slot).map(|v| v as i32)
    }

    fn i64(&self, slot: usize) -> Option<i64> {
        let at = self.at(slot)?;
        Some(i64::from_le_bytes(
            self.buf.get(at..at.checked_add(8)?)?.try_into().ok()?,
        ))
    }

    fn f32(&self, slot: usize) -> Option<f32> {
        self.u32(slot).map(f32::from_bits)
    }

    /// A vector's start and length.
    fn vector(&self, slot: usize) -> Option<(usize, usize)> {
        let at = self.at(slot)?;
        let start = at.checked_add(le32(self.buf, at)? as usize)?;
        let len = le32(self.buf, start)? as usize;
        Some((start + 4, len))
    }

    fn bytes(&self, slot: usize) -> Option<&'a [u8]> {
        let (start, len) = self.vector(slot)?;
        self.buf.get(start..start.checked_add(len)?)
    }

    fn string(&self, slot: usize) -> Option<String> {
        let b = self.bytes(slot)?;
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Some(String::from_utf8_lossy(&b[..end]).into_owned())
    }

    fn u32_vector(&self, slot: usize) -> Option<Vec<u32>> {
        let (start, len) = self.vector(slot)?;
        let bytes = self
            .buf
            .get(start..start.checked_add(len.checked_mul(4)?)?)?;
        Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_round_trip() {
        let inner = Builder::new().i32(0, 7).bytes(3, b"abc").finish();
        let outer = Builder::new()
            .u32(0, MSG_REQ)
            .bytes(1, &inner)
            .i64(2, -5)
            .finish();
        let t = Table::root(&outer).unwrap();
        assert_eq!(t.u32(0), Some(MSG_REQ));
        let i = Table::root(t.bytes(1).unwrap()).unwrap();
        assert_eq!(i.i32(0), Some(7));
        assert_eq!(i.i32(1), None);
        assert_eq!(i.bytes(3), Some(&b"abc"[..]));
        assert_eq!(t.i32(5), None);
    }

    #[test]
    fn matches_oriole_usf_py() {
        // fb_table([(0, "i32", 3), (1, "i32", 9), (2, "i32", 1)]) from
        // oriole_usf.py.
        let ours = Builder::new().i32(0, 3).i32(1, 9).i32(2, 1).finish();
        let py: [u8; 32] = [
            16, 0, 0, 0, 10, 0, 16, 0, 4, 0, 8, 0, 12, 0, 0, 0, 12, 0, 0, 0, 3, 0, 0, 0, 9, 0, 0,
            0, 1, 0, 0, 0,
        ];
        assert_eq!(ours, py);
        // fb_table([(0, "u32", 1), (1, "bytes", b"abc")])
        let ours = Builder::new().u32(0, 1).bytes(1, b"abc").finish();
        let py: [u8; 36] = [
            16, 0, 0, 0, 8, 0, 12, 0, 4, 0, 8, 0, 0, 0, 0, 0, 12, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0,
            3, 0, 0, 0, 97, 98, 99, 0,
        ];
        assert_eq!(ours, py);
    }

    #[test]
    fn malformed_tables_read_as_none() {
        assert!(Table::root(&[]).is_none());
        assert!(Table::root(&[0xff, 0, 0, 0]).is_none());
        let mut t = Builder::new().bytes(0, b"abcd").finish();
        let n = t.len();
        t.truncate(n - 2);
        assert_eq!(Table::root(&t).unwrap().bytes(0), None);
    }

    #[test]
    fn samples_drop_the_timestamp_flags() {
        let mut p = Vec::new();
        for v in [1u32, 0, 10] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&3u16.to_le_bytes());
        p.extend_from_slice(&[1, 8]);
        p.extend_from_slice(&(0x4000_0004_6b1c_4e92u64).to_le_bytes());
        p.extend_from_slice(&5.0f32.to_le_bytes());
        p.extend_from_slice(&0.25f32.to_le_bytes());
        let s = parse_samples(&p);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].handle, s[0].kind), (10, 3));
        assert_eq!(s[0].timestamp, 0x0000_0004_6b1c_4e92);
        assert_eq!(s[0].floats(), [5.0, 0.25]);
        assert!(parse_samples(&p[..10]).is_empty());
    }

    #[test]
    fn step_counter_sample_is_a_u64() {
        // From the Pixel 6's step counter (id 55): 25 steps.
        let sample = "0100000000000000790000001e000108\
                      c33633d9b30800001900000000000000";
        let p: Vec<u8> = (0..sample.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&sample[i..i + 2], 16).unwrap())
            .collect();
        let s = parse_samples(&p);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].handle, s[0].kind), (0x79, kind::STEP_COUNTER));
        assert_eq!(s[0].u64(), Some(25));
    }

    #[test]
    fn info_period_is_an_i64() {
        // The pressure sensor's slowest period, 10 s, does not fit an i32.
        let t = Builder::new().i64(6, 10_000_000_000).finish();
        assert_eq!(Table::root(&t).unwrap().i64(6), Some(10_000_000_000));
    }

    #[test]
    fn registry_file() {
        let r = Registry::parse(
            "# oriole\ncdt 0x36100\nmlb -1\nscript oriole_dvt.reg\nscript append/motion_state.reg\n\
             calibration /p/accel_fac_cal.reg\n",
            Path::new("/t"),
        )
        .unwrap();
        assert_eq!(
            r,
            Registry {
                cdt: 0x36100,
                mlb: -1,
                scripts: vec![
                    Script {
                        path: "/t/oriole_dvt.reg".into(),
                        optional: false,
                    },
                    Script {
                        path: "/t/append/motion_state.reg".into(),
                        optional: false,
                    },
                    Script {
                        path: "/p/accel_fac_cal.reg".into(),
                        optional: true,
                    },
                ],
            }
        );
        assert!(Registry::parse("mlb 1\n", Path::new("/")).is_err());
        assert!(Registry::parse("cdt x\n", Path::new("/")).is_err());
    }
}
