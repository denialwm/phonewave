//! The kernel's fscrypt calls this program makes: a v2 key on a filesystem,
//! a v2 policy on an empty folder, and their status.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use zeroize::Zeroize;

/// The raw key's size: AES-256-XTS takes two 256-bit halves.
pub const KEY_SIZE: usize = 64;
pub const IDENTIFIER_SIZE: usize = 16;

const SET_POLICY: libc::c_ulong = 0x800C_6613;
const GET_POLICY_EX: libc::c_ulong = 0xC009_6616;
const ADD_KEY: libc::c_ulong = 0xC050_6617;
const REMOVE_KEY: libc::c_ulong = 0xC040_6618;
const GET_KEY_STATUS: libc::c_ulong = 0xC080_661A;

const SPEC_IDENTIFIER: u32 = 2;
const POLICY_V2: u8 = 2;
const AES_256_XTS: u8 = 1;
const AES_256_CTS: u8 = 4;
/// The inode number and block number make the IV, so the UFS inline crypto
/// engine's 64-bit data unit numbers hold it.
const IV_INO_LBLK_64: u8 = 0x08;
const STATUS_PRESENT: u32 = 2;

const ADD_HEADER: usize = 80;
const POLICY_V2_SIZE: usize = 24;

fn open_directory(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn ioctl(file: &File, request: libc::c_ulong, argument: &mut [u8]) -> io::Result<()> {
    // SAFETY: `argument` is the request's structure, as large as the kernel reads and writes.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, argument.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn specifier(identifier: &[u8; IDENTIFIER_SIZE], size: usize) -> Vec<u8> {
    let mut argument = vec![0u8; size];
    argument[..4].copy_from_slice(&SPEC_IDENTIFIER.to_le_bytes());
    argument[8..8 + IDENTIFIER_SIZE].copy_from_slice(identifier);
    argument
}

/// Adds `key` to the filesystem that holds `mount` and returns the identifier
/// the kernel derives from it.
pub fn add_key(mount: &Path, key: &[u8; KEY_SIZE]) -> io::Result<[u8; IDENTIFIER_SIZE]> {
    let directory = open_directory(mount)?;
    let mut argument = vec![0u8; ADD_HEADER + KEY_SIZE];
    argument[..4].copy_from_slice(&SPEC_IDENTIFIER.to_le_bytes());
    argument[40..44].copy_from_slice(&(KEY_SIZE as u32).to_le_bytes());
    argument[ADD_HEADER..].copy_from_slice(key);
    let added = ioctl(&directory, ADD_KEY, &mut argument);
    let identifier = argument[8..8 + IDENTIFIER_SIZE]
        .try_into()
        .expect("sixteen bytes");
    argument.zeroize();
    added.map(|()| identifier)
}

/// Takes this program's claim on the key off the filesystem. Files still
/// open keep it until they close.
pub fn remove_key(mount: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
    let directory = open_directory(mount)?;
    ioctl(&directory, REMOVE_KEY, &mut specifier(identifier, 64))
}

/// Whether the filesystem that holds `mount` has the key.
pub fn key_present(mount: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<bool> {
    let directory = open_directory(mount)?;
    let mut argument = specifier(identifier, 128);
    ioctl(&directory, GET_KEY_STATUS, &mut argument)?;
    Ok(u32::from_le_bytes(argument[64..68].try_into().expect("four bytes")) == STATUS_PRESENT)
}

/// Encrypts the empty folder `path` under the key `identifier` names.
pub fn set_policy(path: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
    let directory = open_directory(path)?;
    let mut policy = [0u8; POLICY_V2_SIZE];
    policy[..4].copy_from_slice(&[POLICY_V2, AES_256_XTS, AES_256_CTS, IV_INO_LBLK_64]);
    policy[8..].copy_from_slice(identifier);
    ioctl(&directory, SET_POLICY, &mut policy)
}

/// The key identifier of the folder's policy, or None when it is not encrypted.
pub fn policy(path: &Path) -> io::Result<Option<[u8; IDENTIFIER_SIZE]>> {
    let directory = open_directory(path)?;
    let mut argument = [0u8; 8 + POLICY_V2_SIZE];
    argument[..8].copy_from_slice(&(POLICY_V2_SIZE as u64).to_le_bytes());
    match ioctl(&directory, GET_POLICY_EX, &mut argument) {
        Ok(()) if argument[8] == POLICY_V2 => {
            Ok(Some(argument[16..32].try_into().expect("sixteen bytes")))
        }
        Ok(()) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a version 1 fscrypt policy",
        )),
        Err(error) if error.raw_os_error() == Some(libc::ENODATA) => Ok(None),
        Err(error) => Err(error),
    }
}
