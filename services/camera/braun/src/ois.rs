//! Optical image stabilization (OIS) control and gyro SPI bus arbitration.
//!
//! Two backends are supported behind a single global arbiter:
//! - V4L2 ancillary OIS subdevices exposing `V4L2_CID_IMAGE_STABILIZATION`
//!   (such as ROHM BU24619 on a telephoto module).
//! - Qualcomm Sensing Hub (QSH) ADSP OIS managers over QRTR/QMI protobuf
//!   (such as `Xiaomi ois_manager` controlling an ADSP-owned AK7323).
//!
//! Because multiple OIS controllers on a phone can share the same gyro
//! AUX-SPI bus (e.g. STMicro LSM6DSV), `OisArbiter` enforces strict mutual
//! exclusion: at most one OIS backend may be active at a time, and any
//! outgoing backend is always parked and released before an incoming backend
//! is opened or activated.

use std::fmt;
use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::camera::Camera;
use crate::media::Graph;
use crate::profile::{OisMode, OisProfile};
use crate::v4l2::{self, cid};

/// Qualcomm Sensing Hub (QSH) QRTR/QMI/protobuf wire support for ADSP OIS.
pub mod qsh {
    use std::fmt;
    use std::io;
    use std::mem;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    /// Snapdragon Sensor Core QMI service ID over QRTR.
    pub const SSC_SERVICE: u32 = 400;

    /// QMI message IDs on service 400.
    pub const QMI_SNS_CLIENT_REQ: u16 = 0x20;
    pub const QMI_SNS_CLIENT_IND_SMALL: u16 = 0x21;
    pub const QMI_SNS_CLIENT_IND_LARGE: u16 = 0x22;

    const TLV_RESULT: u8 = 0x02;
    const REPORT_LARGE: u8 = 1;
    const PROCESSOR_APPS: u64 = 1;
    const SUSPEND_WAKEUP: u64 = 0;

    /// Standard and Xiaomi `ois_manager` QSH message IDs.
    pub const MSG_DISABLE: u32 = 10;
    pub const MSG_SUID_REQ: u32 = 512;
    pub const MSG_SET_OIS_MODE: u32 = 525;
    pub const MSG_OIS_CONFIG: u32 = 526;
    pub const MSG_OIS_PARA_CONFIG: u32 = 527;
    pub const MSG_SUID_EVENT: u32 = 768;
    pub const MSG_OIS_MANAGER_EVENT: u32 = 1024;

    const AF_QIPCRTR: libc::c_int = 42;
    const PORT_CTRL: u32 = 0xffff_fffe;
    const TYPE_NEW_SERVER: u32 = 4;
    const TYPE_NEW_LOOKUP: u32 = 10;

    /// 128-bit QSH Sensor UID (`suid_high` followed by `suid_low` in hex).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct Suid {
        pub low: u64,
        pub high: u64,
    }

    impl Suid {
        /// Built-in QSH SUID lookup service.
        pub const LOOKUP: Suid = Suid {
            low: 0xabab_abab_abab_abab,
            high: 0xabab_abab_abab_abab,
        };

        /// Parses a 32-character hex SUID string (high 64 bits then low 64 bits).
        pub fn parse_hex(s: &str) -> Result<Self, String> {
            let trimmed = s.trim();
            if trimmed.len() != 32 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("invalid 32-hex-char QSH SUID '{trimmed}'"));
            }
            let high = u64::from_str_radix(&trimmed[..16], 16)
                .map_err(|error| format!("invalid SUID high word: {error}"))?;
            let low = u64::from_str_radix(&trimmed[16..], 16)
                .map_err(|error| format!("invalid SUID low word: {error}"))?;
            Ok(Self { low, high })
        }

        pub fn encode(self) -> PbWriter {
            PbWriter::new().fixed64(1, self.low).fixed64(2, self.high)
        }

        pub fn decode(buf: &[u8]) -> Option<Self> {
            Some(Self {
                low: pb_field(buf, 1)?.as_u64()?,
                high: pb_field(buf, 2)?.as_u64()?,
            })
        }
    }

    impl fmt::Display for Suid {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{:016x}{:016x}", self.high, self.low)
        }
    }

    /// Verified `CamX::OisMgrMode` integer enum for `Xiaomi ois_manager`.
    #[repr(i32)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum OisMgrMode {
        /// Default active still-photo OIS.
        #[default]
        Still = 0,
        /// Active video / movie OIS.
        Video = 2,
        /// OIS sync trigger.
        SyncTrigger = 3,
        /// Special high-FPS mode.
        HighFps = 4,
        /// Optical centering only (`AK_CenteringOn`).
        CenteringOn = 5,
        /// Centering off / safe park-off (`AK_CenteringOff`).
        CenteringOff = 6,
        /// Hardware sync mode on.
        HwSyncOn = 9,
        /// Manual X/Y Hall positioning.
        Manual = 13,
        /// Gravity-aware park lens (`AK_PowerSaveMove`).
        PowerSaveMove = 15,
    }

    /// Minimal protobuf wire encoder (varints, fixed32, fixed64, bytes).
    #[derive(Default)]
    pub struct PbWriter(Vec<u8>);

    impl PbWriter {
        pub fn new() -> Self {
            Self::default()
        }

        fn key(&mut self, field: u32, wire: u8) {
            self.varint_raw((u64::from(field) << 3) | u64::from(wire));
        }

        fn varint_raw(&mut self, mut v: u64) {
            while v >= 0x80 {
                self.0.push((v as u8) | 0x80);
                v >>= 7;
            }
            self.0.push(v as u8);
        }

        pub fn varint(mut self, field: u32, v: u64) -> Self {
            self.key(field, 0);
            self.varint_raw(v);
            self
        }

        /// Standard protobuf `int32` varint (wire type 0, two's-complement sign extended).
        pub fn int32(self, field: u32, v: i32) -> Self {
            self.varint(field, i64::from(v) as u64)
        }

        pub fn bool(self, field: u32, v: bool) -> Self {
            self.varint(field, u64::from(v))
        }

        pub fn fixed32(mut self, field: u32, v: u32) -> Self {
            self.key(field, 5);
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }

        pub fn fixed64(mut self, field: u32, v: u64) -> Self {
            self.key(field, 1);
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }

        pub fn bytes(mut self, field: u32, v: &[u8]) -> Self {
            self.key(field, 2);
            self.varint_raw(v.len() as u64);
            self.0.extend_from_slice(v);
            self
        }

        pub fn message(self, field: u32, m: PbWriter) -> Self {
            self.bytes(field, &m.0)
        }

        pub fn finish(self) -> Vec<u8> {
            self.0
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PbValue<'a> {
        Varint(u64),
        Fixed64(u64),
        Bytes(&'a [u8]),
        Fixed32(u32),
    }

    impl<'a> PbValue<'a> {
        pub fn as_u64(self) -> Option<u64> {
            match self {
                PbValue::Varint(v) | PbValue::Fixed64(v) => Some(v),
                PbValue::Fixed32(v) => Some(u64::from(v)),
                PbValue::Bytes(_) => None,
            }
        }

        pub fn as_bytes(self) -> Option<&'a [u8]> {
            match self {
                PbValue::Bytes(b) => Some(b),
                _ => None,
            }
        }

        pub fn as_str(self) -> Option<&'a str> {
            std::str::from_utf8(self.as_bytes()?).ok()
        }
    }

    pub struct PbReader<'a> {
        buf: &'a [u8],
    }

    impl<'a> PbReader<'a> {
        pub fn new(buf: &'a [u8]) -> Self {
            Self { buf }
        }

        fn varint(&mut self) -> Option<u64> {
            let mut v = 0u64;
            for shift in (0..64).step_by(7) {
                let (&b, rest) = self.buf.split_first()?;
                self.buf = rest;
                v |= u64::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    return Some(v);
                }
            }
            None
        }

        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            if self.buf.len() < n {
                return None;
            }
            let (head, rest) = self.buf.split_at(n);
            self.buf = rest;
            Some(head)
        }
    }

    impl<'a> Iterator for PbReader<'a> {
        type Item = (u32, PbValue<'a>);

        fn next(&mut self) -> Option<Self::Item> {
            if self.buf.is_empty() {
                return None;
            }
            let key = self.varint()?;
            let field = u32::try_from(key >> 3).ok()?;
            let value = match key & 7 {
                0 => PbValue::Varint(self.varint()?),
                1 => PbValue::Fixed64(u64::from_le_bytes(self.take(8)?.try_into().unwrap())),
                2 => {
                    let n = usize::try_from(self.varint()?).ok()?;
                    PbValue::Bytes(self.take(n)?)
                }
                5 => PbValue::Fixed32(u32::from_le_bytes(self.take(4)?.try_into().unwrap())),
                _ => {
                    self.buf = &[];
                    return None;
                }
            };
            Some((field, value))
        }
    }

    pub fn pb_field(buf: &[u8], field: u32) -> Option<PbValue<'_>> {
        PbReader::new(buf)
            .find(|(f, _)| *f == field)
            .map(|(_, v)| v)
    }

    /// `sns_set_ois_mode` (`msg_id = 525 / 0x20d`): initial session setup.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct SetOisMode {
        pub xgain: i32,
        pub ygain: i32,
        pub xdelay: i32,
        pub ydelay: i32,
        pub xoffset: i32,
        pub yoffset: i32,
        pub mode: OisMgrMode,
        pub macro_dac: i32,
        pub infinity_dac: i32,
        pub focal_length_x1000: i32,
        pub lens_id: i32,
        pub stroke: i32,
    }

    impl SetOisMode {
        pub fn encode(&self) -> Vec<u8> {
            PbWriter::new()
                .int32(1, self.xgain)
                .int32(2, self.ygain)
                .int32(3, self.xdelay)
                .int32(4, self.ydelay)
                .int32(5, self.xoffset)
                .int32(6, self.yoffset)
                .int32(7, self.mode as i32)
                .int32(8, self.macro_dac)
                .int32(9, self.infinity_dac)
                .int32(10, self.focal_length_x1000)
                .int32(11, self.lens_id)
                .int32(12, self.stroke)
                .finish()
        }
    }

    /// `sns_ois_config` (`msg_id = 526 / 0x20e`): runtime mode & frame config.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct OisConfig {
        pub mode: OisMgrMode,
        pub target_xy: i32,
        pub ois_drift: i32,
        pub request_id: u64,
        pub exposure_time_ns: u64,
        pub readout_time_ns: u64,
        pub frame_duration_ns: u64,
        pub stroke: i32,
    }

    impl OisConfig {
        pub fn pack_target_xy(x: i16, y: i16) -> i32 {
            ((i32::from(x)) << 16) | (i32::from(y) & 0xffff)
        }

        /// Encodes fields 1, 2, 3, 4, 5, 6, 7, 12 matching CamX `_has_bits_ = 0x8df`.
        pub fn encode(&self) -> Vec<u8> {
            PbWriter::new()
                .int32(1, self.mode as i32)
                .int32(2, self.target_xy)
                .int32(3, self.ois_drift)
                .varint(4, self.request_id)
                .varint(5, self.exposure_time_ns)
                .varint(6, self.readout_time_ns)
                .varint(7, self.frame_duration_ns)
                .int32(12, self.stroke)
                .finish()
        }
    }

    /// Wraps a sensor payload into `sns_client_request_msg`.
    pub fn encode_client_request(suid: Suid, msg_id: u32, payload: &[u8]) -> Vec<u8> {
        let susp = PbWriter::new()
            .varint(1, PROCESSOR_APPS)
            .varint(2, SUSPEND_WAKEUP);
        let std_req = PbWriter::new().bytes(2, payload);
        PbWriter::new()
            .message(1, suid.encode())
            .fixed32(2, msg_id)
            .message(3, susp)
            .message(4, std_req)
            .finish()
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum QmiKind {
        Request,
        Response,
        Indication,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct QmiMessage {
        pub kind: QmiKind,
        pub txn: u16,
        pub id: u16,
        pub tlvs: Vec<(u8, Vec<u8>)>,
    }

    impl QmiMessage {
        pub fn tlv(&self, t: u8) -> Option<&[u8]> {
            self.tlvs
                .iter()
                .find(|(k, _)| *k == t)
                .map(|(_, v)| v.as_slice())
        }

        pub fn result(&self) -> Result<(), u16> {
            match self.tlv(TLV_RESULT) {
                Some(&[r0, r1, e0, e1]) => {
                    if u16::from_le_bytes([r0, r1]) == 0 {
                        Ok(())
                    } else {
                        Err(u16::from_le_bytes([e0, e1]))
                    }
                }
                _ => Err(0xffff),
            }
        }
    }

    /// Encodes a QMI request (0x20) carrying a u16-LE-length-prefixed `sns_client_request_msg`.
    pub fn encode_qmi_request(txn: u16, qmi_id: u16, request_pb: &[u8]) -> Vec<u8> {
        let mut tlv1 = Vec::with_capacity(2 + request_pb.len());
        tlv1.extend_from_slice(&(request_pb.len() as u16).to_le_bytes());
        tlv1.extend_from_slice(request_pb);
        let tlv16 = [REPORT_LARGE];
        let body_len = (3 + tlv1.len()) + (3 + tlv16.len());
        let mut out = Vec::with_capacity(7 + body_len);
        out.push(0); // QMI Request
        out.extend_from_slice(&txn.to_le_bytes());
        out.extend_from_slice(&qmi_id.to_le_bytes());
        out.extend_from_slice(&(body_len as u16).to_le_bytes());
        out.push(0x01);
        out.extend_from_slice(&(tlv1.len() as u16).to_le_bytes());
        out.extend_from_slice(&tlv1);
        out.push(0x10);
        out.extend_from_slice(&(tlv16.len() as u16).to_le_bytes());
        out.extend_from_slice(&tlv16);
        out
    }

    pub fn decode_qmi_message(buf: &[u8]) -> Result<QmiMessage, &'static str> {
        if buf.len() < 7 {
            return Err("short QMI header");
        }
        let kind = match buf[0] {
            0 => QmiKind::Request,
            2 => QmiKind::Response,
            4 => QmiKind::Indication,
            _ => return Err("unknown QMI message type"),
        };
        let txn = u16::from_le_bytes([buf[1], buf[2]]);
        let id = u16::from_le_bytes([buf[3], buf[4]]);
        let len = u16::from_le_bytes([buf[5], buf[6]]) as usize;
        if len != buf.len() - 7 {
            return Err("QMI length mismatch");
        }
        let mut tlvs = Vec::new();
        let mut rest = &buf[7..];
        while !rest.is_empty() {
            if rest.len() < 3 {
                return Err("truncated QMI TLV header");
            }
            let n = u16::from_le_bytes([rest[1], rest[2]]) as usize;
            if rest.len() < 3 + n {
                return Err("truncated QMI TLV value");
            }
            tlvs.push((rest[0], rest[3..3 + n].to_vec()));
            rest = &rest[3 + n..];
        }
        Ok(QmiMessage {
            kind,
            txn,
            id,
            tlvs,
        })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct QrtrAddr {
        node: u32,
        port: u32,
    }

    #[repr(C)]
    struct SockaddrQrtr {
        family: libc::sa_family_t,
        node: u32,
        port: u32,
    }

    const SOCKADDR_LEN: libc::socklen_t = mem::size_of::<SockaddrQrtr>() as libc::socklen_t;

    fn open_qrtr_socket() -> io::Result<(OwnedFd, QrtrAddr)> {
        let flags = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
        // SAFETY: plain socket(2) call; fd is immediately wrapped in OwnedFd.
        let fd = unsafe { libc::socket(AF_QIPCRTR, flags, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fresh descriptor owned exclusively here.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };

        let mut sa = SockaddrQrtr {
            family: AF_QIPCRTR as libc::sa_family_t,
            node: 0,
            port: 0,
        };
        let mut len = SOCKADDR_LEN;
        // SAFETY: sa and len point to a valid writable SockaddrQrtr.
        if unsafe { libc::getsockname(owned.as_raw_fd(), (&raw mut sa).cast(), &mut len) } < 0 {
            return Err(io::Error::last_os_error());
        }
        sa.port = 0;
        // SAFETY: sa is a valid SockaddrQrtr for bind(2).
        if unsafe { libc::bind(owned.as_raw_fd(), (&raw const sa).cast(), SOCKADDR_LEN) } < 0 {
            return Err(io::Error::last_os_error());
        }
        len = SOCKADDR_LEN;
        // SAFETY: query assigned port after bind(2).
        if unsafe { libc::getsockname(owned.as_raw_fd(), (&raw mut sa).cast(), &mut len) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((
            owned,
            QrtrAddr {
                node: sa.node,
                port: sa.port,
            },
        ))
    }

    fn send_to(fd: &OwnedFd, buf: &[u8], to: QrtrAddr) -> io::Result<()> {
        let sa = SockaddrQrtr {
            family: AF_QIPCRTR as libc::sa_family_t,
            node: to.node,
            port: to.port,
        };
        // SAFETY: buf and sa stay alive across sendto(2).
        let n = unsafe {
            libc::sendto(
                fd.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                0,
                (&raw const sa).cast(),
                SOCKADDR_LEN,
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn recv_from_timeout(
        fd: &OwnedFd,
        buf: &mut [u8],
        deadline: Instant,
    ) -> io::Result<(usize, QrtrAddr)> {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "QRTR timeout"));
            }
            let remaining_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: single valid pollfd.
            let ready = unsafe { libc::poll(&mut pfd, 1, remaining_ms.max(1)) };
            if ready == 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "QRTR timeout"));
            }
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            let mut sa = SockaddrQrtr {
                family: 0,
                node: 0,
                port: 0,
            };
            let mut len = SOCKADDR_LEN;
            // SAFETY: buf, sa, and len are valid writable buffers.
            let n = unsafe {
                libc::recvfrom(
                    fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    0,
                    (&raw mut sa).cast(),
                    &mut len,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok((
                n as usize,
                QrtrAddr {
                    node: sa.node,
                    port: sa.port,
                },
            ));
        }
    }

    fn lookup_service(service_id: u32, timeout: Duration) -> io::Result<QrtrAddr> {
        let (sock, local) = open_qrtr_socket()?;
        let ns = QrtrAddr {
            node: local.node,
            port: PORT_CTRL,
        };
        let mut pkt = [0u8; 20];
        pkt[0..4].copy_from_slice(&TYPE_NEW_LOOKUP.to_le_bytes());
        pkt[4..8].copy_from_slice(&service_id.to_le_bytes());
        send_to(&sock, &pkt, ns)?;

        let deadline = Instant::now() + timeout;
        let mut best: Option<(u32, QrtrAddr)> = None;
        let mut buf = [0u8; 64];
        loop {
            let (n, from) = recv_from_timeout(&sock, &mut buf, deadline)?;
            if from.port != PORT_CTRL || n < 20 {
                continue;
            }
            let word = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
            let (cmd, id, raw_instance, node, port) = (word(0), word(1), word(2), word(3), word(4));
            if cmd != TYPE_NEW_SERVER {
                continue;
            }
            if id == 0 && port == 0 {
                break;
            }
            if id == service_id {
                let instance = raw_instance >> 8;
                if best.is_none_or(|(b_inst, _)| instance < b_inst) {
                    best = Some((instance, QrtrAddr { node, port }));
                }
            }
        }
        best.map(|(_, addr)| addr).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("QRTR service {service_id} not registered"),
            )
        })
    }

    /// Synchronous QRTR client for one QSH session. Dropping closes the socket,
    /// triggering ADSP `ois_manager_inst_deinit` as a hardware failsafe.
    pub struct QrtrClient {
        sock: OwnedFd,
        service: QrtrAddr,
        next_txn: u16,
    }

    impl QrtrClient {
        pub fn connect_ssc(timeout: Duration) -> io::Result<Self> {
            let service = lookup_service(SSC_SERVICE, timeout)?;
            let (sock, _) = open_qrtr_socket()?;
            Ok(Self {
                sock,
                service,
                next_txn: 1,
            })
        }

        pub fn send_request(
            &mut self,
            suid: Suid,
            msg_id: u32,
            payload: &[u8],
            timeout: Duration,
        ) -> io::Result<()> {
            let txn = self.next_txn;
            self.next_txn = txn.checked_add(1).unwrap_or(1);
            let pb = encode_client_request(suid, msg_id, payload);
            let qmi = encode_qmi_request(txn, QMI_SNS_CLIENT_REQ, &pb);
            send_to(&self.sock, &qmi, self.service)?;

            let deadline = Instant::now() + timeout;
            let mut buf = vec![0u8; 4096];
            loop {
                let (n, from) = recv_from_timeout(&self.sock, &mut buf, deadline)?;
                if from != self.service {
                    continue;
                }
                let Ok(msg) = decode_qmi_message(&buf[..n]) else {
                    continue;
                };
                if msg.kind == QmiKind::Response && msg.txn == txn && msg.id == QMI_SNS_CLIENT_REQ {
                    return msg.result().map_err(|code| {
                        io::Error::other(format!("QSH QMI error {code:#06x} for msg {msg_id}"))
                    });
                }
            }
        }

        pub fn lookup_suid(&mut self, data_type: &str, timeout: Duration) -> io::Result<Suid> {
            let req = PbWriter::new()
                .bytes(1, data_type.as_bytes())
                .bool(2, false)
                .bool(3, true)
                .finish();
            self.send_request(Suid::LOOKUP, MSG_SUID_REQ, &req, timeout)?;

            let deadline = Instant::now() + timeout;
            let mut buf = vec![0u8; 8192];
            loop {
                let (n, from) = recv_from_timeout(&self.sock, &mut buf, deadline)?;
                if from != self.service {
                    continue;
                }
                let Ok(msg) = decode_qmi_message(&buf[..n]) else {
                    continue;
                };
                if msg.kind != QmiKind::Indication
                    || (msg.id != QMI_SNS_CLIENT_IND_SMALL && msg.id != QMI_SNS_CLIENT_IND_LARGE)
                {
                    continue;
                }
                let Some(tlv) = msg.tlv(0x02) else {
                    continue;
                };
                if tlv.len() < 2 {
                    continue;
                }
                let pb_len = u16::from_le_bytes([tlv[0], tlv[1]]) as usize;
                let Some(ind_pb) = tlv.get(2..2 + pb_len) else {
                    continue;
                };
                if let Some(uid) = parse_suid_event(ind_pb, data_type) {
                    return Ok(uid);
                }
            }
        }
    }

    fn parse_suid_event(ind_pb: &[u8], want_type: &str) -> Option<Suid> {
        let suid = pb_field(ind_pb, 1)
            .and_then(PbValue::as_bytes)
            .and_then(Suid::decode)?;
        if suid != Suid::LOOKUP {
            return None;
        }
        for (field, val) in PbReader::new(ind_pb) {
            let Some(ev_bytes) = val.as_bytes().filter(|_| field == 2) else {
                continue;
            };
            let Some(msg_id) = pb_field(ev_bytes, 1).and_then(PbValue::as_u64) else {
                continue;
            };
            if msg_id as u32 != MSG_SUID_EVENT {
                continue;
            }
            let Some(payload) = pb_field(ev_bytes, 3).and_then(PbValue::as_bytes) else {
                continue;
            };
            if pb_field(payload, 1).and_then(PbValue::as_str) != Some(want_type) {
                continue;
            }
            if let Some(found) = PbReader::new(payload)
                .filter(|(f, _)| *f == 2)
                .find_map(|(_, v)| Suid::decode(v.as_bytes()?))
            {
                return Some(found);
            }
        }
        None
    }
}

/// Configuration for a camera whose OIS is managed by ADSP QSH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QshOisConfig {
    pub sensor_type: String,
    pub suid: Option<qsh::Suid>,
    pub mode: OisMode,
    pub xgain: i32,
    pub ygain: i32,
    pub xdelay: i32,
    pub ydelay: i32,
    pub xoffset: i32,
    pub yoffset: i32,
    pub macro_dac: i32,
    pub infinity_dac: i32,
    pub focal_length_x1000: i32,
    pub lens_id: i32,
    pub stroke: i32,
}

impl QshOisConfig {
    pub fn from_profile(profile: &OisProfile) -> Result<Self, String> {
        profile.validate()?;
        let suid = match &profile.suid {
            Some(hex) => Some(qsh::Suid::parse_hex(hex)?),
            None => None,
        };
        Ok(Self {
            sensor_type: profile
                .sensor_type
                .clone()
                .unwrap_or_else(|| "ois_manager".to_string()),
            suid,
            mode: profile.mode.unwrap_or(OisMode::Still),
            xgain: profile.xgain.unwrap_or(0),
            ygain: profile.ygain.unwrap_or(0),
            xdelay: profile.xdelay.unwrap_or(0),
            ydelay: profile.ydelay.unwrap_or(0),
            xoffset: profile.xoffset.unwrap_or(0),
            yoffset: profile.yoffset.unwrap_or(0),
            macro_dac: profile.macro_dac.unwrap_or(0),
            infinity_dac: profile.infinity_dac.unwrap_or(0),
            focal_length_x1000: profile
                .focal_length_mm
                .map_or(0, |mm| (mm * 1000.0).round() as i32),
            lens_id: profile.lens_id.unwrap_or(0),
            stroke: profile.stroke.unwrap_or(0),
        })
    }
}

/// How OIS is attached to a discovered camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OisBackend {
    /// Kernel V4L2 subdevice exposing `V4L2_CID_IMAGE_STABILIZATION`.
    V4l2 { entity: String, mode: OisMode },
    /// ADSP Qualcomm Sensing Hub OIS manager over QRTR/QMI.
    Qsh(QshOisConfig),
}

impl fmt::Display for OisBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OisBackend::V4l2 { entity, mode } => {
                write!(f, "v4l2 {entity} ({})", mode.name())
            }
            OisBackend::Qsh(cfg) => match cfg.suid {
                Some(suid) => write!(f, "qsh {} ({suid}, {})", cfg.sensor_type, cfg.mode.name()),
                None => write!(f, "qsh {} ({})", cfg.sensor_type, cfg.mode.name()),
            },
        }
    }
}

/// Runtime state of an OIS controller session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OisState {
    Inactive,
    Centering,
    Active(OisMode),
}

/// Active hardware OIS backend controlled through `OisArbiter`.
pub trait OisSession: Send {
    fn set_mode(&mut self, mode: OisMode) -> io::Result<()>;
    fn park_and_release(&mut self);
    fn state(&self) -> OisState;
}

/// V4L2 `V4L2_CID_IMAGE_STABILIZATION` backend (e.g. ROHM BU24619).
pub struct V4l2OisSession {
    file: Option<File>,
    state: OisState,
}

impl V4l2OisSession {
    pub fn open(graph: &Graph, entity: &str, mode: OisMode) -> io::Result<Self> {
        // Opening the subdev powers it up into safe CenteringOn (SPI Hi-Z).
        // Retry once after a short settle if the shared camera rail or CCI bus
        // returns a transient I2C NACK/error during a rapid lens switch.
        let path = graph.node_path(entity)?;
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
        {
            Ok(file) => file,
            Err(first)
                if matches!(
                    first.raw_os_error(),
                    Some(libc::ENXIO | libc::EIO | libc::EREMOTEIO)
                ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                graph.node(entity)?
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", path.display()),
                ));
            }
        };
        let mut session = Self {
            file: Some(file),
            state: OisState::Centering,
        };
        if let Err(error) = session.set_mode(mode) {
            session.park_and_release();
            return Err(error);
        }
        Ok(session)
    }
}

impl OisSession for V4l2OisSession {
    fn set_mode(&mut self, mode: OisMode) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Err(io::Error::other("V4L2 OIS session is closed"));
        };
        match mode {
            OisMode::Off => {
                self.park_and_release();
                Ok(())
            }
            OisMode::Centering => {
                v4l2::set(file, cid::IMAGE_STABILIZATION, 0)?;
                self.state = OisState::Centering;
                Ok(())
            }
            OisMode::Still | OisMode::Video => {
                v4l2::set(file, cid::IMAGE_STABILIZATION, 1)?;
                self.state = OisState::Active(mode);
                Ok(())
            }
        }
    }

    fn park_and_release(&mut self) {
        if let Some(file) = self.file.take() {
            // Explicitly release gyro SPI before closing fd (which also runs
            // the kernel driver's synchronous 80 ms soft-landing park).
            let _ = v4l2::set(&file, cid::IMAGE_STABILIZATION, 0);
            drop(file);
        }
        self.state = OisState::Inactive;
    }

    fn state(&self) -> OisState {
        self.state
    }
}

impl Drop for V4l2OisSession {
    fn drop(&mut self) {
        self.park_and_release();
    }
}

/// ADSP QSH OIS backend (e.g. `Xiaomi ois_manager` for Wide AK7323).
pub struct QshOisSession {
    client: Option<qsh::QrtrClient>,
    suid: qsh::Suid,
    stroke: i32,
    request_id: u64,
    state: OisState,
}

impl QshOisSession {
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    const TEARDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

    pub fn open(cfg: &QshOisConfig) -> io::Result<Self> {
        let mut client = qsh::QrtrClient::connect_ssc(Self::TIMEOUT)?;
        let suid = match cfg.suid {
            Some(suid) => suid,
            None => client.lookup_suid(&cfg.sensor_type, Self::TIMEOUT)?,
        };

        // Always start safely in optical centering (AK_CenteringOn = 5) via
        // msg_id 525 before switching to active stabilization via msg_id 526.
        let init = qsh::SetOisMode {
            xgain: cfg.xgain,
            ygain: cfg.ygain,
            xdelay: cfg.xdelay,
            ydelay: cfg.ydelay,
            xoffset: cfg.xoffset,
            yoffset: cfg.yoffset,
            mode: qsh::OisMgrMode::CenteringOn,
            macro_dac: cfg.macro_dac,
            infinity_dac: cfg.infinity_dac,
            focal_length_x1000: cfg.focal_length_x1000,
            lens_id: cfg.lens_id,
            stroke: cfg.stroke,
        };
        client.send_request(suid, qsh::MSG_SET_OIS_MODE, &init.encode(), Self::TIMEOUT)?;

        let mut session = Self {
            client: Some(client),
            suid,
            stroke: cfg.stroke,
            request_id: 0,
            state: OisState::Centering,
        };
        if let Err(error) = session.set_mode(cfg.mode) {
            session.park_and_release();
            return Err(error);
        }
        Ok(session)
    }

    fn send_config(
        &mut self,
        mode: qsh::OisMgrMode,
        timeout: std::time::Duration,
    ) -> io::Result<()> {
        let Some(client) = &mut self.client else {
            return Err(io::Error::other("QSH OIS session is closed"));
        };
        self.request_id = self.request_id.wrapping_add(1);
        let cfg = qsh::OisConfig {
            mode,
            target_xy: 0,
            ois_drift: 0,
            request_id: self.request_id,
            exposure_time_ns: 0,
            readout_time_ns: 0,
            frame_duration_ns: 0,
            stroke: self.stroke,
        };
        client.send_request(self.suid, qsh::MSG_OIS_CONFIG, &cfg.encode(), timeout)
    }
}

impl OisSession for QshOisSession {
    fn set_mode(&mut self, mode: OisMode) -> io::Result<()> {
        match mode {
            OisMode::Off => {
                self.park_and_release();
                Ok(())
            }
            OisMode::Centering => {
                self.send_config(qsh::OisMgrMode::CenteringOn, Self::TIMEOUT)?;
                self.state = OisState::Centering;
                Ok(())
            }
            OisMode::Still => {
                self.send_config(qsh::OisMgrMode::Still, Self::TIMEOUT)?;
                self.state = OisState::Active(OisMode::Still);
                Ok(())
            }
            OisMode::Video => {
                self.send_config(qsh::OisMgrMode::Video, Self::TIMEOUT)?;
                self.state = OisState::Active(OisMode::Video);
                Ok(())
            }
        }
    }

    fn park_and_release(&mut self) {
        if self.client.is_some() {
            // Best-effort safe park: AK_CenteringOff (6), then DISABLE (10),
            // then close QRTR socket so ADSP runs ois_manager_inst_deinit.
            let _ = self.send_config(qsh::OisMgrMode::CenteringOff, Self::TEARDOWN_TIMEOUT);
            if let Some(mut client) = self.client.take() {
                let _ =
                    client.send_request(self.suid, qsh::MSG_DISABLE, &[], Self::TEARDOWN_TIMEOUT);
                drop(client);
            }
        }
        self.state = OisState::Inactive;
    }

    fn state(&self) -> OisState {
        self.state
    }
}

impl Drop for QshOisSession {
    fn drop(&mut self) {
        self.park_and_release();
    }
}

struct ActiveOis {
    token: u64,
    owner: String,
    session: Box<dyn OisSession>,
}

/// Global mutual-exclusion arbiter protecting the shared OIS gyro AUX-SPI bus.
pub struct OisArbiter {
    active: Mutex<Option<ActiveOis>>,
    next_token: AtomicU64,
}

impl OisArbiter {
    pub const fn new() -> Self {
        Self {
            active: Mutex::new(None),
            next_token: AtomicU64::new(1),
        }
    }

    /// Parks and releases any active OIS session before opening the incoming one.
    pub fn acquire<F>(&self, owner: impl Into<String>, open: F) -> io::Result<OisGuard<'_>>
    where
        F: FnOnce() -> io::Result<Box<dyn OisSession>>,
    {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut outgoing) = guard.take() {
            outgoing.session.park_and_release();
            drop(outgoing);
        }
        let session = open()?;
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        *guard = Some(ActiveOis {
            token,
            owner: owner.into(),
            session,
        });
        Ok(OisGuard {
            arbiter: self,
            token,
        })
    }

    /// Parks and releases whichever OIS session is currently active, if any.
    pub fn park_all(&self) {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut outgoing) = guard.take() {
            outgoing.session.park_and_release();
            drop(outgoing);
        }
    }

    pub fn active_owner(&self) -> Option<String> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|entry| entry.owner.clone())
    }

    pub fn active_state(&self) -> Option<OisState> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|entry| entry.session.state())
    }

    fn set_mode(&self, token: u64, mode: OisMode) -> io::Result<()> {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = guard.as_mut().filter(|e| e.token == token) else {
            return Err(io::Error::other("OIS session is no longer active"));
        };
        entry.session.set_mode(mode)
    }

    fn release(&self, token: u64) {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_ref().is_some_and(|e| e.token == token)
            && let Some(mut outgoing) = guard.take()
        {
            outgoing.session.park_and_release();
            drop(outgoing);
        }
    }
}

/// RAII handle that parks and releases its OIS backend on `Drop`.
pub struct OisGuard<'a> {
    arbiter: &'a OisArbiter,
    token: u64,
}

impl OisGuard<'_> {
    pub fn set_mode(&self, mode: OisMode) -> io::Result<()> {
        self.arbiter.set_mode(self.token, mode)
    }
}

impl Drop for OisGuard<'_> {
    fn drop(&mut self) {
        self.arbiter.release(self.token);
    }
}

/// Process-wide OIS arbiter ensuring Wide and Telephoto OIS never overlap.
pub fn arbiter() -> &'static OisArbiter {
    static ARBITER: OnceLock<OisArbiter> = OnceLock::new();
    ARBITER.get_or_init(OisArbiter::new)
}

/// Parks any outgoing OIS and activates `camera`'s OIS backend if configured.
pub fn open_for_camera(camera: &Camera, graph: &Graph) -> io::Result<Option<OisGuard<'static>>> {
    let Some(backend) = &camera.ois else {
        arbiter().park_all();
        return Ok(None);
    };
    let guard = arbiter().acquire(camera.id.clone(), || match backend {
        OisBackend::V4l2 { entity, mode } => {
            Ok(Box::new(V4l2OisSession::open(graph, entity, *mode)?))
        }
        OisBackend::Qsh(cfg) => Ok(Box::new(QshOisSession::open(cfg)?)),
    })?;
    Ok(Some(guard))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::qsh::*;
    use super::*;

    #[test]
    fn suid_parses_akmoismanager001() {
        let suid = Suid::parse_hex("313030524547414e414d53494f4d4b41").unwrap();
        assert_eq!(suid.low, 0x414d_5349_4f4d_4b41);
        assert_eq!(suid.high, 0x3130_3052_4547_414e);
        let mut ascii = [0u8; 16];
        ascii[..8].copy_from_slice(&suid.low.to_le_bytes());
        ascii[8..].copy_from_slice(&suid.high.to_le_bytes());
        assert_eq!(&ascii, b"AKMOISMANAGER001");
        assert_eq!(suid.to_string(), "313030524547414e414d53494f4d4b41");

        assert!(Suid::parse_hex("short").is_err());
        assert!(Suid::parse_hex("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());
    }

    #[test]
    fn sns_ois_config_wire_encoding() {
        let msg = OisConfig {
            mode: OisMgrMode::CenteringOff,
            target_xy: OisConfig::pack_target_xy(-12, 34),
            ois_drift: 1,
            request_id: 42,
            exposure_time_ns: 10_000_000,
            readout_time_ns: 5_000_000,
            frame_duration_ns: 33_333_333,
            stroke: 0,
        };
        let bytes = msg.encode();
        let fields: Vec<(u32, PbValue<'_>)> = PbReader::new(&bytes).collect();
        assert_eq!(fields.len(), 8);
        assert_eq!(
            fields[0],
            (1, PbValue::Varint(OisMgrMode::CenteringOff as u64))
        );
        assert_eq!(
            fields[1],
            (
                2,
                PbValue::Varint(i64::from(OisConfig::pack_target_xy(-12, 34)) as u64)
            )
        );
        assert_eq!(fields[2], (3, PbValue::Varint(1)));
        assert_eq!(fields[3], (4, PbValue::Varint(42)));
        assert_eq!(fields[4], (5, PbValue::Varint(10_000_000)));
        assert_eq!(fields[5], (6, PbValue::Varint(5_000_000)));
        assert_eq!(fields[6], (7, PbValue::Varint(33_333_333)));
        assert_eq!(fields[7], (12, PbValue::Varint(0)));

        // Verify exact wire tags for all 8 CamX 0x8df fields.
        assert_eq!(bytes[0], 0x08);
        assert_eq!(bytes[1], 6);
        assert_eq!(bytes[2], 0x10);
    }

    #[test]
    fn sns_set_ois_mode_wire_encoding() {
        let msg = SetOisMode {
            xgain: 11259,
            ygain: 13718,
            xdelay: 0,
            ydelay: -3,
            xoffset: 10,
            yoffset: -20,
            mode: OisMgrMode::CenteringOn,
            macro_dac: 900,
            infinity_dac: 120,
            focal_length_x1000: 6320,
            lens_id: 1,
            stroke: 0,
        };
        let bytes = msg.encode();
        let fields: Vec<(u32, PbValue<'_>)> = PbReader::new(&bytes).collect();
        assert_eq!(fields.len(), 12);
        assert_eq!(fields[0], (1, PbValue::Varint(11259)));
        assert_eq!(fields[1], (2, PbValue::Varint(13718)));
        assert_eq!(fields[2], (3, PbValue::Varint(0)));
        assert_eq!(fields[3], (4, PbValue::Varint((-3i64) as u64)));
        assert_eq!(fields[4], (5, PbValue::Varint(10)));
        assert_eq!(fields[5], (6, PbValue::Varint((-20i64) as u64)));
        assert_eq!(fields[6], (7, PbValue::Varint(5)));
        assert_eq!(fields[7], (8, PbValue::Varint(900)));
        assert_eq!(fields[8], (9, PbValue::Varint(120)));
        assert_eq!(fields[9], (10, PbValue::Varint(6320)));
        assert_eq!(fields[10], (11, PbValue::Varint(1)));
        assert_eq!(fields[11], (12, PbValue::Varint(0)));
    }

    #[test]
    fn client_request_and_qmi_framing() {
        let suid = Suid::parse_hex("313030524547414e414d53494f4d4b41").unwrap();
        let payload = OisConfig {
            mode: OisMgrMode::Still,
            ..Default::default()
        }
        .encode();
        let req_pb = encode_client_request(suid, MSG_OIS_CONFIG, &payload);
        assert_eq!(
            pb_field(&req_pb, 1)
                .and_then(PbValue::as_bytes)
                .and_then(Suid::decode),
            Some(suid)
        );
        assert_eq!(pb_field(&req_pb, 2), Some(PbValue::Fixed32(MSG_OIS_CONFIG)));
        let susp = pb_field(&req_pb, 3).and_then(PbValue::as_bytes).unwrap();
        assert_eq!(pb_field(susp, 1), Some(PbValue::Varint(1)));
        assert_eq!(pb_field(susp, 2), Some(PbValue::Varint(0)));
        let std_req = pb_field(&req_pb, 4).and_then(PbValue::as_bytes).unwrap();
        assert_eq!(
            pb_field(std_req, 2).and_then(PbValue::as_bytes),
            Some(payload.as_slice())
        );

        let qmi_bytes = encode_qmi_request(7, QMI_SNS_CLIENT_REQ, &req_pb);
        let decoded = decode_qmi_message(&qmi_bytes).unwrap();
        assert_eq!(decoded.kind, QmiKind::Request);
        assert_eq!(decoded.txn, 7);
        assert_eq!(decoded.id, QMI_SNS_CLIENT_REQ);
        let tlv1 = decoded.tlv(0x01).unwrap();
        assert_eq!(
            u16::from_le_bytes([tlv1[0], tlv1[1]]) as usize,
            req_pb.len()
        );
        assert_eq!(&tlv1[2..], req_pb.as_slice());
        assert_eq!(decoded.tlv(0x10), Some(&[1u8][..]));

        // Decode a QMI success response and an error response.
        let ok_resp = [2u8, 7, 0, 0x20, 0, 7, 0, 0x02, 4, 0, 0, 0, 0, 0];
        let parsed_ok = decode_qmi_message(&ok_resp).unwrap();
        assert_eq!(parsed_ok.kind, QmiKind::Response);
        assert_eq!(parsed_ok.result(), Ok(()));

        let err_resp = [2u8, 7, 0, 0x20, 0, 7, 0, 0x02, 4, 0, 1, 0, 0x2a, 0];
        let parsed_err = decode_qmi_message(&err_resp).unwrap();
        assert_eq!(parsed_err.result(), Err(0x2a));
    }

    struct MockLog {
        events: Vec<String>,
        concurrent: usize,
        max_concurrent: usize,
    }

    struct MockOis {
        name: String,
        state: OisState,
        parked: bool,
        log: Arc<Mutex<MockLog>>,
    }

    impl MockOis {
        fn open(name: &str, mode: OisMode, log: Arc<Mutex<MockLog>>) -> Box<dyn OisSession> {
            {
                let mut l = log.lock().unwrap();
                l.concurrent += 1;
                l.max_concurrent = l.max_concurrent.max(l.concurrent);
                l.events.push(format!("open:{name}:{}", mode.name()));
            }
            let state = match mode {
                OisMode::Off => OisState::Inactive,
                OisMode::Centering => OisState::Centering,
                OisMode::Still | OisMode::Video => OisState::Active(mode),
            };
            Box::new(Self {
                name: name.to_string(),
                state,
                parked: false,
                log,
            })
        }
    }

    impl OisSession for MockOis {
        fn set_mode(&mut self, mode: OisMode) -> io::Result<()> {
            if mode == OisMode::Off {
                self.park_and_release();
                return Ok(());
            }
            self.state = match mode {
                OisMode::Centering => OisState::Centering,
                OisMode::Still | OisMode::Video => OisState::Active(mode),
                OisMode::Off => unreachable!(),
            };
            self.log
                .lock()
                .unwrap()
                .events
                .push(format!("mode:{}:{}", self.name, mode.name()));
            Ok(())
        }

        fn park_and_release(&mut self) {
            if !self.parked {
                self.parked = true;
                self.state = OisState::Inactive;
                let mut l = self.log.lock().unwrap();
                l.concurrent -= 1;
                l.events.push(format!("park:{}", self.name));
            }
        }

        fn state(&self) -> OisState {
            self.state
        }
    }

    impl Drop for MockOis {
        fn drop(&mut self) {
            self.park_and_release();
        }
    }

    #[test]
    fn ois_state_machine_transitions() {
        let log = Arc::new(Mutex::new(MockLog {
            events: Vec::new(),
            concurrent: 0,
            max_concurrent: 0,
        }));
        let arbiter = OisArbiter::new();
        {
            let guard = arbiter
                .acquire("s5kjn5", || {
                    Ok(MockOis::open("tele", OisMode::Centering, log.clone()))
                })
                .unwrap();
            assert_eq!(arbiter.active_state(), Some(OisState::Centering));
            guard.set_mode(OisMode::Still).unwrap();
            assert_eq!(
                arbiter.active_state(),
                Some(OisState::Active(OisMode::Still))
            );
            guard.set_mode(OisMode::Video).unwrap();
            assert_eq!(
                arbiter.active_state(),
                Some(OisState::Active(OisMode::Video))
            );
            guard.set_mode(OisMode::Centering).unwrap();
            assert_eq!(arbiter.active_state(), Some(OisState::Centering));
        }
        assert_eq!(arbiter.active_owner(), None);
        let l = log.lock().unwrap();
        assert_eq!(l.concurrent, 0);
        assert_eq!(
            l.events,
            vec![
                "open:tele:centering",
                "mode:tele:still",
                "mode:tele:video",
                "mode:tele:centering",
                "park:tele",
            ]
        );
    }

    #[test]
    fn arbiter_enforces_strict_mutual_exclusion_and_park_before_activate() {
        let log = Arc::new(Mutex::new(MockLog {
            events: Vec::new(),
            concurrent: 0,
            max_concurrent: 0,
        }));
        let arbiter = OisArbiter::new();

        // 1. Activate Wide QSH OIS.
        let wide_guard = arbiter
            .acquire("ovx9500", || {
                Ok(MockOis::open("wide_qsh", OisMode::Still, log.clone()))
            })
            .unwrap();
        assert_eq!(arbiter.active_owner().as_deref(), Some("ovx9500"));

        // 2. Switch directly to Telephoto V4L2 OIS while wide_guard is still held:
        //    arbiter MUST park wide_qsh BEFORE opening tele_v4l2.
        let tele_guard = arbiter
            .acquire("s5kjn5", || {
                Ok(MockOis::open("tele_v4l2", OisMode::Still, log.clone()))
            })
            .unwrap();
        assert_eq!(arbiter.active_owner().as_deref(), Some("s5kjn5"));

        // Dropping the superseded wide_guard must NOT affect tele_v4l2.
        drop(wide_guard);
        assert_eq!(arbiter.active_owner().as_deref(), Some("s5kjn5"));
        assert_eq!(
            arbiter.active_state(),
            Some(OisState::Active(OisMode::Still))
        );

        // 3. Failing to open incoming Wide OIS must still leave Telephoto parked.
        let failed = arbiter.acquire("ovx9500", || Err(io::Error::other("adsp offline")));
        assert!(failed.is_err());
        assert_eq!(arbiter.active_owner(), None);

        // Dropping superseded tele_guard is a clean no-op.
        drop(tele_guard);

        // 4. Re-activate Wide OIS, then switch to non-OIS camera via park_all().
        let _wide2 = arbiter
            .acquire("ovx9500", || {
                Ok(MockOis::open("wide_qsh", OisMode::Video, log.clone()))
            })
            .unwrap();
        arbiter.park_all();
        assert_eq!(arbiter.active_owner(), None);

        let l = log.lock().unwrap();
        assert_eq!(l.concurrent, 0);
        assert_eq!(l.max_concurrent, 1);
        assert_eq!(
            l.events,
            vec![
                "open:wide_qsh:still",
                "park:wide_qsh",
                "open:tele_v4l2:still",
                "park:tele_v4l2",
                "open:wide_qsh:video",
                "park:wide_qsh",
            ]
        );
    }
}
