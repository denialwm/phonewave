//! The key of the phone's encrypted folders, released by the lock PIN.
//!
//! The person's folders use fscrypt v2 under one 64-byte key, AES-256-XTS
//! for contents and AES-256-CTS for names, with inode and block numbers as
//! the IV so the UFS inline crypto engine does the work. The key lives only
//! sealed: AES-256-GCM under an Argon2id hash of the lock PIN, wrapped in a
//! hardware KeyMint AES-256-GCM key bound to TrustZone Gatekeeper where the
//! phone provides both, in root's state folder. Until the PIN is typed after
//! boot the folders stay encrypted and a marker in `/run` says so; the PIN
//! releases the key to the filesystem, and the service keeps it until
//! shutdown so a PIN set again with the account password can seal it anew.

pub mod fscrypt;
pub mod migrate;
pub mod protect;
pub mod protocol;
pub mod service;
pub mod store;
pub mod tee;

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const STATE_DIRECTORY: &str = "/var/lib/phonewave-encryption";
pub const SOCKET: &str = "/run/phonewave-encryption/unlock.sock";

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut filled = 0;
    while filled < N {
        // SAFETY: the pointer and length describe the unfilled part of `bytes`.
        let count = unsafe { libc::getrandom(bytes[filled..].as_mut_ptr().cast(), N - filled, 0) };
        if count < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
            continue;
        }
        filled += count as usize;
    }
    Ok(bytes)
}

/// The mount point of the filesystem that holds `path`.
pub fn mount_point(path: &Path) -> io::Result<PathBuf> {
    let mut current = std::fs::canonicalize(path)?;
    let device = std::fs::metadata(&current)?.dev();
    while let Some(parent) = current.parent() {
        if std::fs::metadata(parent)?.dev() != device {
            break;
        }
        current = parent.to_path_buf();
    }
    Ok(current)
}
