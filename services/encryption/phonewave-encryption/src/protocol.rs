//! The unlock socket's framing. A request is a 24-byte header and two
//! secrets; a reply is 24 bytes.
//!
//! Request: `PWEN1\0\0\0`, op u32, first secret's length u32, second's u32,
//! zero u32, then the secrets. Reply: `PWER1\0\0\0`, status i32 (0 or a
//! negative errno), wait in ms u32, flags u32, the PIN's length u32. All
//! little endian.

use std::io::{self, Read};

use zeroize::Zeroizing;

pub const HEADER_SIZE: usize = 24;
pub const REPLY_SIZE: usize = 24;
pub const SECRET_MAX: usize = 1024;

/// Flags, `STATUS`, answers and every reply carries.
pub const SET_UP: u32 = 1;
pub const UNLOCKED: u32 = 2;
pub const HAS_PIN: u32 = 4;
/// The service holds the key since this boot's unlock, so the account
/// password can set a new PIN or configure a recovery key.
pub const HELD: u32 = 8;
/// An independent 48-digit recovery key seal is configured.
pub const HAS_RECOVERY: u32 = 16;
/// The active PIN seal is wrapped under TrustZone KeyMint + Gatekeeper.
pub const HARDWARE_KEYMINT: u32 = 32;
/// The phone has TrustZone KeyMint and Gatekeeper this boot, set up or not:
/// without it a PIN seals the key alone.
pub const TRUSTZONE: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// No secrets.
    Status = 1,
    /// The PIN.
    Unlock = 2,
    /// The current PIN, the new one; either is empty while the PIN is off.
    Change = 3,
    /// The caller's account password, the new PIN (empty turns it off).
    Reset = 4,
    /// The first PIN: only root, only once.
    Setup = 5,
    /// Unlocks with the 48-digit recovery key without touching TrustZone.
    Recover = 6,
    /// Reseals an existing key under TrustZone KeyMint + Gatekeeper (root only).
    ResealTee = 7,
    /// Sets or removes (empty first) the optional 48-digit recovery key (root only).
    SetRecovery = 8,
    /// No secrets: whether the key can be sealed now the way the next PIN
    /// would seal it. Asked before Gatekeeper changes the PIN, which a
    /// TrustZone seal has to follow in the same boot.
    Check = 9,
}

impl Op {
    fn from_u32(value: u32) -> Option<Self> {
        Some(match value {
            1 => Self::Status,
            2 => Self::Unlock,
            3 => Self::Change,
            4 => Self::Reset,
            5 => Self::Setup,
            6 => Self::Recover,
            7 => Self::ResealTee,
            8 => Self::SetRecovery,
            9 => Self::Check,
            _ => return None,
        })
    }
}

pub struct Request {
    pub op: Op,
    pub first: Zeroizing<Vec<u8>>,
    pub second: Zeroizing<Vec<u8>>,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

/// One request, or None when the header is not valid.
pub fn read_request(stream: &mut impl Read) -> io::Result<Option<Request>> {
    let mut header = [0u8; HEADER_SIZE];
    stream.read_exact(&mut header)?;
    let (first, second) = (u32_at(&header, 12) as usize, u32_at(&header, 16) as usize);
    let Some(op) = Op::from_u32(u32_at(&header, 8)) else {
        return Ok(None);
    };
    let valid = &header[..8] == b"PWEN1\0\0\0"
        && u32_at(&header, 20) == 0
        && first <= SECRET_MAX
        && second <= SECRET_MAX
        && match op {
            Op::Status | Op::Check => first == 0 && second == 0,
            Op::Unlock | Op::Setup | Op::SetRecovery => second == 0,
            Op::Recover | Op::ResealTee => first != 0 && second == 0,
            Op::Change => true,
            Op::Reset => first != 0,
        };
    if !valid {
        return Ok(None);
    }
    let mut request = Request {
        op,
        first: Zeroizing::new(vec![0; first]),
        second: Zeroizing::new(vec![0; second]),
    };
    stream.read_exact(&mut request.first)?;
    stream.read_exact(&mut request.second)?;
    Ok(Some(request))
}

pub fn request(op: Op, first: &[u8], second: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(HEADER_SIZE + first.len() + second.len()));
    bytes.extend_from_slice(b"PWEN1\0\0\0");
    bytes.extend_from_slice(&(op as u32).to_le_bytes());
    bytes.extend_from_slice(&(first.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(second.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(first);
    bytes.extend_from_slice(second);
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// 0, or a negative errno: EACCES a wrong PIN or password, EAGAIN wait
    /// `wait_ms`, ENOENT not set up, ENOKEY the key is not held for a reset,
    /// EEXIST already set up, EPERM not allowed.
    pub status: i32,
    pub wait_ms: u32,
    pub flags: u32,
    /// Digits in the PIN, 0 while it is off: the lock screen draws one slot
    /// per digit before the home it would read it from is unlocked.
    pub pin_length: u32,
}

impl Reply {
    pub fn encode(&self) -> [u8; REPLY_SIZE] {
        let mut bytes = [0u8; REPLY_SIZE];
        bytes[..8].copy_from_slice(b"PWER1\0\0\0");
        bytes[8..12].copy_from_slice(&self.status.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.wait_ms.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.flags.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.pin_length.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8; REPLY_SIZE]) -> Option<Self> {
        (&bytes[..8] == b"PWER1\0\0\0").then(|| Self {
            status: u32_at(bytes, 8) as i32,
            wait_ms: u32_at(bytes, 12),
            flags: u32_at(bytes, 16),
            pin_length: u32_at(bytes, 20),
        })
    }
}
