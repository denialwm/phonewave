//! Clients for the root-only disk-key KeyMint socket and the hardware
//! Gatekeeper socket. Both sockets are verified to belong to root via
//! `SO_PEERCRED`, and all PINs, tokens and plaintext buffers are zeroized.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use zeroize::{Zeroize, Zeroizing};

pub const KEYMINT_SOCKET: &str = "/run/phonewave-keymint/disk.sock";
pub const GATEKEEPER_SOCKET: &str = "/run/gatekeeper/worker.sock";
pub const GATEKEEPER_UID: u32 = 941_003;
pub const HAT_SIZE: usize = 69;
pub const NONCE_SIZE: usize = 12;
const KEY_BLOB_MAX: usize = 8192;
const DATA_MAX: usize = 4096 + 16;
const TIMEOUT: Duration = Duration::from_secs(25);

const KM_REQ_MAGIC: &[u8; 8] = b"PWKM1\0\0\0";
const KM_RSP_MAGIC: &[u8; 8] = b"PWKR1\0\0\0";
const KM_HDR_SIZE: usize = 32;

const KM_OP_GENERATE_KEY: u32 = 1;
const KM_OP_BEGIN: u32 = 2;
const KM_OP_FINISH: u32 = 4;
const KM_OP_ABORT: u32 = 5;
const KM_OP_UPGRADE_KEY: u32 = 6;
const KM_OP_DELETE_KEY: u32 = 7;

const KM_PURPOSE_ENCRYPT: u64 = 0;
const KM_PURPOSE_DECRYPT: u64 = 1;

const GK_REQ_MAGIC: &[u8; 8] = b"NXGK1\0\0\0";
const GK_RSP_MAGIC: &[u8; 8] = b"NXGR1\0\0\0";
const GK_OP_VERIFY: u32 = 3;

pub struct VerifiedToken {
    pub sid: u64,
    pub token: Zeroizing<[u8; HAT_SIZE]>,
}

#[derive(Debug)]
pub enum TeeError {
    /// Wrong PIN rejected by Gatekeeper, or KeyMint rejected auth token.
    AuthRejected,
    /// Gatekeeper throttled wrong PINs; wait this many milliseconds.
    Throttled(u32),
    /// KeyMint key blob needs upgrade after OS/patch level changed.
    KeyRequiresUpgrade,
    /// AES-GCM tag verification failed in KeyMint.
    BadCiphertext,
    /// Hardware TEE or Gatekeeper enrollment is not available.
    Unavailable(String),
    /// Unexpected transport, protocol, or TEE error.
    Failed(String),
}

impl std::fmt::Display for TeeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AuthRejected => f.write_str("TEE rejected the credential"),
            Self::Throttled(ms) => write!(f, "TEE throttled credential for {ms} ms"),
            Self::KeyRequiresUpgrade => f.write_str("KeyMint key blob requires upgrade"),
            Self::BadCiphertext => f.write_str("KeyMint authentication tag failed"),
            Self::Unavailable(msg) => write!(f, "TEE unavailable: {msg}"),
            Self::Failed(msg) => write!(f, "TEE failed: {msg}"),
        }
    }
}

impl std::error::Error for TeeError {}

/// TEE-neutral interface for Gatekeeper + KeyMint disk-key wrapping.
pub trait TeeProvider {
    /// True when both the hardware Gatekeeper and disk-key KeyMint sockets exist.
    fn available(&self) -> bool;

    /// Verify `pin` against hardware Gatekeeper's stored enrollment for `challenge`.
    fn gatekeeper_verify(&self, challenge: u64, pin: &[u8]) -> Result<VerifiedToken, TeeError>;

    /// Generate an AES-256-GCM KeyMint key bound to `sid` (fresh HAT per use).
    fn keymint_generate_key(&self, sid: u64) -> Result<Vec<u8>, TeeError>;

    /// Upgrade a KeyMint key blob; returns `Some(new_blob)` if upgraded, `None` if unchanged.
    fn keymint_upgrade_key(&self, key_blob: &[u8]) -> Result<Option<Vec<u8>>, TeeError>;

    /// Delete a KeyMint key blob (never DeleteAllKeys).
    fn keymint_delete_key(&self, key_blob: &[u8]) -> Result<(), TeeError>;

    /// Seal `plaintext` with KeyMint AES-256-GCM using a fresh Gatekeeper HAT
    /// bound to the TA's operation handle (`BEGIN(ENCRYPT) -> GK VERIFY -> FINISH`).
    fn keymint_seal(
        &self,
        key_blob: &[u8],
        aad: &[u8],
        plaintext: &[u8],
        pin: &[u8],
    ) -> Result<([u8; NONCE_SIZE], Vec<u8>), TeeError>;

    /// Unwrap `ciphertext` with KeyMint AES-256-GCM using a fresh Gatekeeper HAT
    /// (`BEGIN(DECRYPT) -> GK VERIFY -> FINISH`).
    fn keymint_open(
        &self,
        key_blob: &[u8],
        nonce: &[u8; NONCE_SIZE],
        aad: &[u8],
        ciphertext: &[u8],
        pin: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, TeeError>;
}

/// Real AF_UNIX client speaking to `/run/phonewave-keymint/disk.sock` and
/// `/run/gatekeeper/worker.sock`.
#[derive(Clone, Debug)]
pub struct UnixTee {
    keymint_socket: String,
    gatekeeper_socket: String,
}

impl Default for UnixTee {
    fn default() -> Self {
        Self::new(KEYMINT_SOCKET, GATEKEEPER_SOCKET)
    }
}

impl UnixTee {
    pub fn new(keymint_socket: impl Into<String>, gatekeeper_socket: impl Into<String>) -> Self {
        Self {
            keymint_socket: keymint_socket.into(),
            gatekeeper_socket: gatekeeper_socket.into(),
        }
    }
}

fn is_socket(path: &str) -> bool {
    fs::symlink_metadata(Path::new(path)).is_ok_and(|meta| meta.file_type().is_socket())
}

fn connect_root(path: &str) -> Result<UnixStream, TeeError> {
    let stream = UnixStream::connect(path)
        .map_err(|error| TeeError::Unavailable(format!("connect {path}: {error}")))?;
    // SAFETY: ucred is plain data; getsockopt fills it when it returns 0.
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &raw mut size,
        )
    } == 0
        && size as usize == std::mem::size_of::<libc::ucred>()
        && peer.uid == 0;
    if !ok {
        return Err(TeeError::Unavailable(format!(
            "{path} is not owned by root"
        )));
    }
    stream
        .set_read_timeout(Some(TIMEOUT))
        .map_err(|error| TeeError::Failed(format!("socket timeout: {error}")))?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .map_err(|error| TeeError::Failed(format!("socket timeout: {error}")))?;
    Ok(stream)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes"))
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("eight bytes"))
}

struct KmReply {
    status: i32,
    km_error: i32,
    aux: u64,
    payload: Zeroizing<Vec<u8>>,
}

fn km_exchange(
    stream: &mut UnixStream,
    op: u32,
    arg: u64,
    p1: &[u8],
    p2: &[u8],
    p3: &[u8],
    max_reply: usize,
) -> Result<KmReply, TeeError> {
    let mut packet = Zeroizing::new(Vec::with_capacity(
        KM_HDR_SIZE + p1.len() + p2.len() + p3.len(),
    ));
    packet.extend_from_slice(KM_REQ_MAGIC);
    packet.extend_from_slice(&op.to_le_bytes());
    packet.extend_from_slice(&(p1.len() as u32).to_le_bytes());
    packet.extend_from_slice(&arg.to_le_bytes());
    packet.extend_from_slice(&(p2.len() as u32).to_le_bytes());
    packet.extend_from_slice(&(p3.len() as u32).to_le_bytes());
    packet.extend_from_slice(p1);
    packet.extend_from_slice(p2);
    packet.extend_from_slice(p3);
    stream
        .write_all(&packet)
        .map_err(|error| TeeError::Failed(format!("keymint write: {error}")))?;
    drop(packet);

    let mut hdr = [0u8; KM_HDR_SIZE];
    stream
        .read_exact(&mut hdr)
        .map_err(|error| TeeError::Failed(format!("keymint read: {error}")))?;
    if &hdr[..8] != KM_RSP_MAGIC || u32_at(&hdr, 28) != 0 {
        return Err(TeeError::Failed("invalid keymint reply header".into()));
    }
    let status = u32_at(&hdr, 8) as i32;
    let km_error = u32_at(&hdr, 12) as i32;
    let aux = u64_at(&hdr, 16);
    let len1 = u32_at(&hdr, 24) as usize;
    if len1 > max_reply {
        return Err(TeeError::Failed("keymint reply exceeds bound".into()));
    }
    let mut payload = Zeroizing::new(vec![0u8; len1]);
    if len1 > 0 {
        stream
            .read_exact(&mut payload)
            .map_err(|error| TeeError::Failed(format!("keymint payload read: {error}")))?;
    }
    Ok(KmReply {
        status,
        km_error,
        aux,
        payload,
    })
}

fn map_km_error(op: &str, status: i32, km_error: i32) -> TeeError {
    if status == -libc::ESTALE || km_error == -62 {
        TeeError::KeyRequiresUpgrade
    } else if status == -libc::EACCES || km_error == -26 {
        TeeError::AuthRejected
    } else if status == -libc::EBADMSG || km_error == -30 {
        TeeError::BadCiphertext
    } else {
        TeeError::Failed(format!("{op} failed: status={status} km={km_error}"))
    }
}

fn km_abort_best_effort(stream: &mut UnixStream, op_handle: u64) {
    let _ = km_exchange(stream, KM_OP_ABORT, op_handle, &[], &[], &[], 0);
}

impl TeeProvider for UnixTee {
    fn available(&self) -> bool {
        is_socket(&self.keymint_socket) && is_socket(&self.gatekeeper_socket)
    }

    fn gatekeeper_verify(&self, challenge: u64, pin: &[u8]) -> Result<VerifiedToken, TeeError> {
        if pin.is_empty() || pin.len() > 1024 {
            return Err(TeeError::AuthRejected);
        }
        let mut stream = connect_root(&self.gatekeeper_socket)?;
        let mut packet = Zeroizing::new(vec![0u8; 48 + pin.len()]);
        packet[..8].copy_from_slice(GK_REQ_MAGIC);
        packet[8..12].copy_from_slice(&GK_OP_VERIFY.to_le_bytes());
        packet[16..24].copy_from_slice(&challenge.to_le_bytes());
        // sid = 0 and handle_len = 0 ask the root-owned worker to verify
        // against its stored live enrollment.
        packet[36..40].copy_from_slice(&(pin.len() as u32).to_le_bytes());
        packet[48..].copy_from_slice(pin);
        stream
            .write_all(&packet)
            .map_err(|error| TeeError::Failed(format!("gatekeeper write: {error}")))?;
        drop(packet);

        let mut hdr = [0u8; 40];
        stream
            .read_exact(&mut hdr)
            .map_err(|error| TeeError::Failed(format!("gatekeeper read: {error}")))?;
        if &hdr[..8] != GK_RSP_MAGIC || u32_at(&hdr, 20) != GATEKEEPER_UID || u32_at(&hdr, 36) != 0
        {
            return Err(TeeError::Failed("invalid gatekeeper reply header".into()));
        }
        let status = u32_at(&hdr, 8) as i32;
        let service = u32_at(&hdr, 12) as i32;
        let retry_ms = u32_at(&hdr, 16);
        let sid = u64_at(&hdr, 24);
        let len = u32_at(&hdr, 32) as usize;
        if status != 0 {
            return match (status, service, retry_ms) {
                (s, -1, 0) if s == -libc::EACCES => Err(TeeError::AuthRejected),
                (s, -2, ms) if s == -libc::EAGAIN && ms > 0 => Err(TeeError::Throttled(ms)),
                (s, _, _) if s == -libc::ENOENT => {
                    Err(TeeError::Unavailable("no gatekeeper enrollment".into()))
                }
                _ => Err(TeeError::Failed(format!(
                    "gatekeeper verify failed: status={status} service={service}"
                ))),
            };
        }
        if service != 0 || retry_ms != 0 || sid == 0 || len != HAT_SIZE {
            return Err(TeeError::Failed("invalid gatekeeper token metadata".into()));
        }
        let mut token = Zeroizing::new([0u8; HAT_SIZE]);
        stream
            .read_exact(token.as_mut())
            .map_err(|error| TeeError::Failed(format!("gatekeeper token read: {error}")))?;
        let mut extra = [0u8; 1];
        if !matches!(stream.read(&mut extra), Ok(0)) {
            return Err(TeeError::Failed(
                "trailing bytes in gatekeeper reply".into(),
            ));
        }
        if token[0] != 0
            || u64_at(token.as_ref(), 1) != challenge
            || u64_at(token.as_ref(), 9) != sid
            || token[25..29] != [0, 0, 0, 1]
            || token[37..].iter().all(|byte| *byte == 0)
        {
            return Err(TeeError::Failed("invalid hardware auth token".into()));
        }
        Ok(VerifiedToken { sid, token })
    }

    fn keymint_generate_key(&self, sid: u64) -> Result<Vec<u8>, TeeError> {
        if sid == 0 {
            return Err(TeeError::Failed("zero secure user id".into()));
        }
        let mut stream = connect_root(&self.keymint_socket)?;
        let reply = km_exchange(
            &mut stream,
            KM_OP_GENERATE_KEY,
            sid,
            &[],
            &[],
            &[],
            KEY_BLOB_MAX,
        )?;
        if reply.status != 0 {
            return Err(map_km_error("generate_key", reply.status, reply.km_error));
        }
        if reply.payload.is_empty() {
            return Err(TeeError::Failed("empty key blob from keymint".into()));
        }
        Ok(reply.payload.to_vec())
    }

    fn keymint_upgrade_key(&self, key_blob: &[u8]) -> Result<Option<Vec<u8>>, TeeError> {
        let mut stream = connect_root(&self.keymint_socket)?;
        let reply = km_exchange(
            &mut stream,
            KM_OP_UPGRADE_KEY,
            0,
            key_blob,
            &[],
            &[],
            KEY_BLOB_MAX,
        )?;
        if reply.status != 0 {
            return Err(map_km_error("upgrade_key", reply.status, reply.km_error));
        }
        if reply.payload.is_empty() {
            Ok(None)
        } else {
            Ok(Some(reply.payload.to_vec()))
        }
    }

    fn keymint_delete_key(&self, key_blob: &[u8]) -> Result<(), TeeError> {
        let mut stream = connect_root(&self.keymint_socket)?;
        let reply = km_exchange(&mut stream, KM_OP_DELETE_KEY, 0, key_blob, &[], &[], 0)?;
        if reply.status != 0 {
            return Err(map_km_error("delete_key", reply.status, reply.km_error));
        }
        Ok(())
    }

    fn keymint_seal(
        &self,
        key_blob: &[u8],
        aad: &[u8],
        plaintext: &[u8],
        pin: &[u8],
    ) -> Result<([u8; NONCE_SIZE], Vec<u8>), TeeError> {
        let mut stream = connect_root(&self.keymint_socket)?;
        let begin = km_exchange(
            &mut stream,
            KM_OP_BEGIN,
            KM_PURPOSE_ENCRYPT,
            key_blob,
            &[],
            &[],
            NONCE_SIZE,
        )?;
        if begin.status != 0 {
            return Err(map_km_error("begin encrypt", begin.status, begin.km_error));
        }
        let op_handle = begin.aux;
        if op_handle == 0 || begin.payload.len() != NONCE_SIZE {
            if op_handle != 0 {
                km_abort_best_effort(&mut stream, op_handle);
            }
            return Err(TeeError::Failed("invalid begin encrypt reply".into()));
        }
        let mut nonce = [0u8; NONCE_SIZE];
        nonce.copy_from_slice(&begin.payload);

        let verified = match self.gatekeeper_verify(op_handle, pin) {
            Ok(verified) => verified,
            Err(error) => {
                km_abort_best_effort(&mut stream, op_handle);
                return Err(error);
            }
        };

        let finish = km_exchange(
            &mut stream,
            KM_OP_FINISH,
            op_handle,
            aad,
            plaintext,
            verified.token.as_ref(),
            DATA_MAX,
        )?;
        if finish.status != 0 {
            return Err(map_km_error(
                "finish encrypt",
                finish.status,
                finish.km_error,
            ));
        }
        if finish.payload.len() != plaintext.len() + 16 {
            return Err(TeeError::Failed(format!(
                "unexpected keymint ciphertext length {}",
                finish.payload.len()
            )));
        }
        Ok((nonce, finish.payload.to_vec()))
    }

    fn keymint_open(
        &self,
        key_blob: &[u8],
        nonce: &[u8; NONCE_SIZE],
        aad: &[u8],
        ciphertext: &[u8],
        pin: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, TeeError> {
        let mut stream = connect_root(&self.keymint_socket)?;
        let begin = km_exchange(
            &mut stream,
            KM_OP_BEGIN,
            KM_PURPOSE_DECRYPT,
            key_blob,
            nonce,
            &[],
            0,
        )?;
        if begin.status != 0 {
            return Err(map_km_error("begin decrypt", begin.status, begin.km_error));
        }
        let op_handle = begin.aux;
        if op_handle == 0 {
            return Err(TeeError::Failed("zero op handle on begin decrypt".into()));
        }

        let verified = match self.gatekeeper_verify(op_handle, pin) {
            Ok(verified) => verified,
            Err(error) => {
                km_abort_best_effort(&mut stream, op_handle);
                return Err(error);
            }
        };

        let finish = km_exchange(
            &mut stream,
            KM_OP_FINISH,
            op_handle,
            aad,
            ciphertext,
            verified.token.as_ref(),
            DATA_MAX,
        )?;
        if finish.status != 0 {
            return Err(map_km_error(
                "finish decrypt",
                finish.status,
                finish.km_error,
            ));
        }
        let mut out = Zeroizing::new(finish.payload.to_vec());
        if out.is_empty() {
            out.zeroize();
            return Err(TeeError::Failed("empty plaintext from keymint".into()));
        }
        Ok(out)
    }
}

/// Maps a `TeeError` to a wire reply `(status, wait_ms)`.
pub fn error_to_reply(error: &TeeError) -> (i32, u32) {
    match error {
        TeeError::AuthRejected => (-libc::EACCES, 0),
        TeeError::Throttled(ms) => (-libc::EAGAIN, (*ms).max(1)),
        TeeError::Unavailable(_) => (-libc::ENODEV, 0),
        TeeError::BadCiphertext => (-libc::EBADMSG, 0),
        TeeError::KeyRequiresUpgrade => (-libc::ESTALE, 0),
        TeeError::Failed(_) => (-libc::EIO, 0),
    }
}

/// No-op TEE provider for software-only environments and unit tests.
pub struct NoTee;

impl TeeProvider for NoTee {
    fn available(&self) -> bool {
        false
    }

    fn gatekeeper_verify(&self, _challenge: u64, _pin: &[u8]) -> Result<VerifiedToken, TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }

    fn keymint_generate_key(&self, _sid: u64) -> Result<Vec<u8>, TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }

    fn keymint_upgrade_key(&self, _key_blob: &[u8]) -> Result<Option<Vec<u8>>, TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }

    fn keymint_delete_key(&self, _key_blob: &[u8]) -> Result<(), TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }

    fn keymint_seal(
        &self,
        _key_blob: &[u8],
        _aad: &[u8],
        _plaintext: &[u8],
        _pin: &[u8],
    ) -> Result<([u8; NONCE_SIZE], Vec<u8>), TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }

    fn keymint_open(
        &self,
        _key_blob: &[u8],
        _nonce: &[u8; NONCE_SIZE],
        _aad: &[u8],
        _ciphertext: &[u8],
        _pin: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, TeeError> {
        Err(TeeError::Unavailable("no hardware TEE".into()))
    }
}

/// Helper to check whether the hardware sockets exist on this host.
pub fn hardware_available() -> bool {
    UnixTee::default().available()
}

/// Probe helper: ensures `io::Error` doesn't go unused if callers need it.
#[allow(dead_code)]
fn _io_check(_: io::Error) {}
