//! Root's state folder: the key identifier, the filesystems that use the key,
//! the key sealed with the PIN (and optionally wrapped under TrustZone KeyMint),
//! an optional independent 48-digit recovery seal, and the count of wrong PINs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::fscrypt::{IDENTIFIER_SIZE, KEY_SIZE};
use crate::random;

const STATE_VERSION: u32 = 1;
const MAX_STATE: u64 = 131_072;
// Argon2id, heavier than the lock screen's checks: one try a boot is
// worth a fraction of a second.
const MEMORY_KIB: u32 = 128 * 1024;
const PASSES: u32 = 4;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const PRE_TEE_BACKUP: &str = "state.pre-tee";

/// Number of decimal digits in an optional BitLocker-style recovery key
/// (8 groups of 6 digits, ~159 bits of entropy).
pub const RECOVERY_DIGITS: usize = 48;

/// Hardware KeyMint wrapping metadata around the Argon2id-sealed inner blob.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyMintLayer {
    /// Gatekeeper secure user ID the KeyMint key is bound to.
    pub sid: u64,
    /// Opaque hardware KeyMint key blob.
    #[serde(with = "hex")]
    pub key_blob: Vec<u8>,
    /// 12-byte TA-generated AES-256-GCM nonce for the outer wrap.
    #[serde(with = "hex")]
    pub nonce: Vec<u8>,
}

/// The key sealed with a secret: AES-256-GCM under Argon2id of the PIN,
/// optionally wrapped in an outer KeyMint AES-256-GCM layer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sealed {
    pub memory_kib: u32,
    pub passes: u32,
    #[serde(with = "hex")]
    pub salt: Vec<u8>,
    #[serde(with = "hex")]
    pub nonce: Vec<u8>,
    #[serde(with = "hex")]
    pub sealed: Vec<u8>,
    /// False once the PIN is off: the empty secret seals the key and the
    /// phone unlocks it at boot by itself.
    pub pin: bool,
    /// When present, `sealed` holds the KeyMint outer AES-256-GCM ciphertext
    /// wrapping the inner Argon2id AES-256-GCM ciphertext.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymint: Option<KeyMintLayer>,
}

/// Optional independent seal of the 64-byte fscrypt key under a 48-digit
/// recovery key, usable if TrustZone Gatekeeper or KeyMint state is lost.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoverySealed {
    pub memory_kib: u32,
    pub passes: u32,
    #[serde(with = "hex")]
    pub salt: Vec<u8>,
    #[serde(with = "hex")]
    pub nonce: Vec<u8>,
    #[serde(with = "hex")]
    pub sealed: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    #[serde(with = "hex")]
    pub identifier: Vec<u8>,
    /// Mount points of the filesystems whose folders use the key.
    pub filesystems: Vec<PathBuf>,
    pub key: Sealed,
    pub failures: u32,
    /// Wall-clock milliseconds of the last wrong PIN.
    pub failed_at_ms: u64,
    /// Digits in the PIN, for the lock screen.
    #[serde(default)]
    pub pin_length: u32,
    /// Optional independent recovery seal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoverySealed>,
    /// The boot in which the key moved into TrustZone: `state.pre-tee`, the
    /// seal before, goes once TrustZone unlocks it in a later boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_tee_boot: Option<String>,
}

/// Android's software Gatekeeper's schedule: a 30 s wait after every fifth
/// wrong PIN up to ten, after each one up to thirty, then doubling every ten.
pub fn timeout_ms(failures: u32) -> u64 {
    match failures {
        0 => 0,
        1..=10 if failures.is_multiple_of(5) => 30_000,
        1..=10 => 0,
        11..=29 => 30_000,
        30..=139 => 30_000 << ((failures - 30) / 10),
        _ => DAY_MS,
    }
}

impl State {
    pub fn identifier(&self) -> io::Result<[u8; IDENTIFIER_SIZE]> {
        self.identifier
            .as_slice()
            .try_into()
            .map_err(|_| invalid("key identifier"))
    }

    /// How long the next try waits. A clock set back waits the whole time.
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        let timeout = timeout_ms(self.failures);
        if timeout == 0 {
            return 0;
        }
        match now_ms.checked_sub(self.failed_at_ms) {
            Some(elapsed) => timeout.saturating_sub(elapsed),
            None => timeout,
        }
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("invalid {what}"))
}

fn kek(
    secret: &[u8],
    salt: &[u8],
    memory_kib: u32,
    passes: u32,
) -> io::Result<Zeroizing<[u8; 32]>> {
    let params =
        Params::new(memory_kib, passes, 1, Some(32)).map_err(|_| invalid("Argon2 parameters"))?;
    let mut kek = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(secret, salt, kek.as_mut())
        .map_err(|_| invalid("Argon2 input"))?;
    Ok(kek)
}

fn associated(identifier: &[u8]) -> Vec<u8> {
    let mut bytes = b"phonewave-encryption key v1\0".to_vec();
    bytes.extend_from_slice(identifier);
    bytes
}

/// Associated data bound into the outer KeyMint AES-256-GCM layer.
pub fn keymint_associated(identifier: &[u8]) -> Vec<u8> {
    let mut bytes = b"phonewave-encryption keymint v1\0".to_vec();
    bytes.extend_from_slice(identifier);
    bytes
}

fn recovery_associated(identifier: &[u8]) -> Vec<u8> {
    let mut bytes = b"phonewave-encryption recovery v1\0".to_vec();
    bytes.extend_from_slice(identifier);
    bytes
}

/// Seals `key` with `secret`; the empty secret means the PIN is off.
pub fn seal(key: &[u8; KEY_SIZE], identifier: &[u8], secret: &[u8]) -> io::Result<Sealed> {
    seal_with(key, identifier, secret, MEMORY_KIB, PASSES)
}

pub(crate) fn seal_with(
    key: &[u8; KEY_SIZE],
    identifier: &[u8],
    secret: &[u8],
    memory_kib: u32,
    passes: u32,
) -> io::Result<Sealed> {
    let salt = random::<16>()?;
    let nonce = random::<12>()?;
    let kek = kek(secret, &salt, memory_kib, passes)?;
    let cipher = Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| invalid("key"))?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: key,
                aad: &associated(identifier),
            },
        )
        .map_err(|_| invalid("key"))?;
    Ok(Sealed {
        memory_kib,
        passes,
        salt: salt.to_vec(),
        nonce: nonce.to_vec(),
        sealed,
        pin: !secret.is_empty(),
        keymint: None,
    })
}

/// Decrypts an inner Argon2id-sealed blob (`ciphertext`), returning the 64-byte
/// key or None when `secret` does not match.
pub fn open_inner(
    sealed: &Sealed,
    identifier: &[u8],
    ciphertext: &[u8],
    secret: &[u8],
) -> io::Result<Option<Zeroizing<[u8; KEY_SIZE]>>> {
    if sealed.nonce.len() != 12 || sealed.salt.len() < 16 {
        return Err(invalid("sealed key"));
    }
    let kek = kek(secret, &sealed.salt, sealed.memory_kib, sealed.passes)?;
    let cipher = Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| invalid("key"))?;
    let Ok(mut opened) = cipher.decrypt(
        Nonce::from_slice(&sealed.nonce),
        Payload {
            msg: ciphertext,
            aad: &associated(identifier),
        },
    ) else {
        return Ok(None);
    };
    let key = <[u8; KEY_SIZE]>::try_from(opened.as_slice()).map(Zeroizing::new);
    opened.zeroize();
    key.map(Some).map_err(|_| invalid("sealed key"))
}

/// Opens a software-only seal (`keymint == None`). Refuses hardware-wrapped
/// seals so callers never bypass KeyMint.
pub fn open(
    sealed: &Sealed,
    identifier: &[u8],
    secret: &[u8],
) -> io::Result<Option<Zeroizing<[u8; KEY_SIZE]>>> {
    if sealed.keymint.is_some() {
        return Err(invalid("hardware-sealed key requires KeyMint"));
    }
    open_inner(sealed, identifier, &sealed.sealed, secret)
}

/// Generates a 48-digit recovery key formatted as eight 6-digit groups
/// separated by hyphens (`XXXXXX-XXXXXX-...`). Uses unbiased rejection sampling.
pub fn generate_recovery_key() -> io::Result<Zeroizing<String>> {
    let mut digits = Zeroizing::new([0u8; RECOVERY_DIGITS]);
    let mut filled = 0usize;
    while filled < RECOVERY_DIGITS {
        let mut chunk = Zeroizing::new(random::<64>()?);
        for &byte in chunk.iter() {
            if byte < 250 {
                digits[filled] = b'0' + (byte % 10);
                filled += 1;
                if filled == RECOVERY_DIGITS {
                    break;
                }
            }
        }
        chunk.zeroize();
    }
    let mut formatted = Zeroizing::new(String::with_capacity(RECOVERY_DIGITS + 7));
    for (idx, &d) in digits.iter().enumerate() {
        if idx > 0 && idx % 6 == 0 {
            formatted.push('-');
        }
        formatted.push(d as char);
    }
    Ok(formatted)
}

/// Strips hyphens and ASCII whitespace and checks that exactly 48 decimal
/// digits remain.
pub fn normalize_recovery_key(input: &[u8]) -> Option<Zeroizing<[u8; RECOVERY_DIGITS]>> {
    let mut out = Zeroizing::new([0u8; RECOVERY_DIGITS]);
    let mut len = 0usize;
    for &byte in input {
        if matches!(byte, b'-' | b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if !byte.is_ascii_digit() || len >= RECOVERY_DIGITS {
            return None;
        }
        out[len] = byte;
        len += 1;
    }
    (len == RECOVERY_DIGITS).then_some(out)
}

/// Independently seals `key` under a normalized 48-digit recovery key.
pub fn seal_recovery(
    key: &[u8; KEY_SIZE],
    identifier: &[u8],
    digits: &[u8; RECOVERY_DIGITS],
) -> io::Result<RecoverySealed> {
    seal_recovery_with(key, identifier, digits, MEMORY_KIB, PASSES)
}

pub(crate) fn seal_recovery_with(
    key: &[u8; KEY_SIZE],
    identifier: &[u8],
    digits: &[u8; RECOVERY_DIGITS],
    memory_kib: u32,
    passes: u32,
) -> io::Result<RecoverySealed> {
    let salt = random::<16>()?;
    let nonce = random::<12>()?;
    let kek = kek(digits, &salt, memory_kib, passes)?;
    let cipher = Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| invalid("recovery key"))?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: key,
                aad: &recovery_associated(identifier),
            },
        )
        .map_err(|_| invalid("recovery key"))?;
    Ok(RecoverySealed {
        memory_kib,
        passes,
        salt: salt.to_vec(),
        nonce: nonce.to_vec(),
        sealed,
    })
}

/// Unwraps `key` from an independent recovery seal.
pub fn open_recovery(
    recovery: &RecoverySealed,
    identifier: &[u8],
    digits: &[u8; RECOVERY_DIGITS],
) -> io::Result<Option<Zeroizing<[u8; KEY_SIZE]>>> {
    if recovery.nonce.len() != 12 || recovery.salt.len() < 16 {
        return Err(invalid("recovery seal"));
    }
    let kek = kek(digits, &recovery.salt, recovery.memory_kib, recovery.passes)?;
    let cipher = Aes256Gcm::new_from_slice(kek.as_ref()).map_err(|_| invalid("recovery key"))?;
    let Ok(mut opened) = cipher.decrypt(
        Nonce::from_slice(&recovery.nonce),
        Payload {
            msg: &recovery.sealed,
            aad: &recovery_associated(identifier),
        },
    ) else {
        return Ok(None);
    };
    let key = <[u8; KEY_SIZE]>::try_from(opened.as_slice()).map(Zeroizing::new);
    opened.zeroize();
    key.map(Some).map_err(|_| invalid("recovery seal"))
}

/// Root's state folder.
pub struct Store {
    directory: PathBuf,
}

impl Store {
    pub fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    pub fn load(&self) -> io::Result<Option<State>> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.path("state"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_STATE)
            .read_to_end(&mut bytes)?;
        let state: State = serde_json::from_slice(&bytes).map_err(|_| invalid("state"))?;
        if state.version != STATE_VERSION {
            return Err(invalid("state version"));
        }
        state.identifier()?;
        Ok(Some(state))
    }

    /// Writes a sibling and renames it over the state, so a crash keeps the
    /// old one.
    pub fn save(&self, state: &State) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        let staging = self.path(".state.new");
        let _ = fs::remove_file(&staging);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)?;
            file.write_all(&serde_json::to_vec_pretty(state)?)?;
            file.sync_all()?;
            fs::rename(&staging, self.path("state"))?;
            File::open(&self.directory)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }

    /// Copies the current `state` file to `state.pre-tee` (`0600`, fsynced)
    /// when no backup exists yet, so the pre-TrustZone seal stays intact
    /// until after a reboot unlock succeeds.
    pub fn backup_pre_tee(&self) -> io::Result<()> {
        let backup = self.path(PRE_TEE_BACKUP);
        if backup.exists() {
            return Ok(());
        }
        let mut src = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.path("state"))?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut src)
            .take(MAX_STATE)
            .read_to_end(&mut bytes)?;
        let staging = self.path(".state.pre-tee.new");
        let _ = fs::remove_file(&staging);
        let result = (|| {
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)?;
            dst.write_all(&bytes)?;
            dst.sync_all()?;
            fs::rename(&staging, &backup)?;
            File::open(&self.directory)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }

    pub fn has_pre_tee_backup(&self) -> bool {
        self.path(PRE_TEE_BACKUP).exists()
    }

    /// Removes `state.pre-tee` once the TrustZone seal has unlocked the phone
    /// after a reboot. Returns true if a backup file was removed.
    pub fn remove_pre_tee_backup(&self) -> io::Result<bool> {
        let backup = self.path(PRE_TEE_BACKUP);
        match fs::remove_file(&backup) {
            Ok(()) => {
                File::open(&self.directory)?.sync_all()?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn new_state(
        identifier: &[u8; IDENTIFIER_SIZE],
        filesystem: &Path,
        key: Sealed,
        pin_length: u32,
    ) -> State {
        State {
            version: STATE_VERSION,
            identifier: identifier.to_vec(),
            filesystems: vec![filesystem.to_path_buf()],
            key,
            failures: 0,
            failed_at_ms: 0,
            pin_length,
            recovery: None,
            pre_tee_boot: None,
        }
    }
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        let text: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        serializer.serialize_str(&text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() % 2 != 0 {
            return Err(serde::de::Error::custom("odd hex length"));
        }
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).map_err(serde::de::Error::custom))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cheap(key: &[u8; KEY_SIZE], identifier: &[u8], secret: &[u8]) -> Sealed {
        seal_with(key, identifier, secret, 64, 1).unwrap()
    }

    #[test]
    fn the_pin_opens_the_key_and_nothing_else() {
        let key = [9u8; KEY_SIZE];
        let identifier = [1u8; IDENTIFIER_SIZE];
        let sealed = cheap(&key, &identifier, b"123456");
        assert!(sealed.pin);
        assert_eq!(
            *open(&sealed, &identifier, b"123456").unwrap().unwrap(),
            key
        );
        assert!(open(&sealed, &identifier, b"123457").unwrap().is_none());
        assert!(open(&sealed, &identifier, b"").unwrap().is_none());
        // The key is bound to its identifier.
        assert!(
            open(&sealed, &[2u8; IDENTIFIER_SIZE], b"123456")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_empty_secret_means_the_pin_is_off() {
        let key = [3u8; KEY_SIZE];
        let sealed = cheap(&key, &[0u8; IDENTIFIER_SIZE], b"");
        assert!(!sealed.pin);
        assert_eq!(
            *open(&sealed, &[0u8; IDENTIFIER_SIZE], b"")
                .unwrap()
                .unwrap(),
            key
        );
    }

    #[test]
    fn state_round_trips_with_keymint_and_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::at(directory.path().join("state-folder"));
        assert!(store.load().unwrap().is_none());
        let mut sealed = cheap(&[5u8; KEY_SIZE], &[7u8; IDENTIFIER_SIZE], b"000000");
        sealed.keymint = Some(KeyMintLayer {
            sid: 0xdeadbeefcafebabe,
            key_blob: vec![1, 2, 3, 4],
            nonce: vec![9; 12],
        });
        let mut state = Store::new_state(&[7u8; IDENTIFIER_SIZE], Path::new("/"), sealed, 6);
        let rec_key = generate_recovery_key().unwrap();
        let digits = normalize_recovery_key(rec_key.as_bytes()).unwrap();
        state.recovery = Some(
            seal_recovery_with(&[5u8; KEY_SIZE], &[7u8; IDENTIFIER_SIZE], &digits, 64, 1).unwrap(),
        );
        store.save(&state).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.identifier().unwrap(), [7u8; IDENTIFIER_SIZE]);
        assert_eq!(loaded.key.keymint.as_ref().unwrap().sid, 0xdeadbeefcafebabe);
        assert!(open(&loaded.key, &[7u8; IDENTIFIER_SIZE], b"000000").is_err());
        let recovered = open_recovery(
            loaded.recovery.as_ref().unwrap(),
            &[7u8; IDENTIFIER_SIZE],
            &digits,
        )
        .unwrap()
        .unwrap();
        assert_eq!(*recovered, [5u8; KEY_SIZE]);
    }

    #[test]
    fn recovery_key_format_and_normalization() {
        let key = generate_recovery_key().unwrap();
        assert_eq!(key.len(), 48 + 7);
        assert_eq!(key.chars().filter(|&c| c == '-').count(), 7);
        let norm = normalize_recovery_key(key.as_bytes()).unwrap();
        let spaced = format!("  {} \n", key.replace('-', " "));
        assert_eq!(normalize_recovery_key(spaced.as_bytes()).unwrap(), norm);
        assert!(normalize_recovery_key(b"123456").is_none());
        let mut bad = key.as_bytes().to_vec();
        bad[0] = b'a';
        assert!(normalize_recovery_key(&bad).is_none());
    }

    #[test]
    fn pre_tee_backup_keeps_original_until_removed() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::at(directory.path().join("state-folder"));
        let state = Store::new_state(
            &[7u8; IDENTIFIER_SIZE],
            Path::new("/"),
            cheap(&[5u8; KEY_SIZE], &[7u8; IDENTIFIER_SIZE], b"111111"),
            6,
        );
        store.save(&state).unwrap();
        assert!(!store.has_pre_tee_backup());
        store.backup_pre_tee().unwrap();
        assert!(store.has_pre_tee_backup());
        // Calling backup_pre_tee again must not overwrite the original backup.
        let mut state2 = state.clone();
        state2.pin_length = 8;
        store.save(&state2).unwrap();
        store.backup_pre_tee().unwrap();
        let backup_bytes = fs::read(store.directory().join(PRE_TEE_BACKUP)).unwrap();
        let backup_state: State = serde_json::from_slice(&backup_bytes).unwrap();
        assert_eq!(backup_state.pin_length, 6);
        assert!(store.remove_pre_tee_backup().unwrap());
        assert!(!store.has_pre_tee_backup());
        assert!(!store.remove_pre_tee_backup().unwrap());
    }

    #[test]
    fn waits_follow_the_schedule() {
        assert_eq!(timeout_ms(4), 0);
        assert_eq!(timeout_ms(5), 30_000);
        assert_eq!(timeout_ms(11), 30_000);
        assert_eq!(timeout_ms(40), 60_000);
        assert_eq!(timeout_ms(500), DAY_MS);
        let mut state = Store::new_state(
            &[0u8; IDENTIFIER_SIZE],
            Path::new("/"),
            cheap(&[0u8; KEY_SIZE], &[0u8; IDENTIFIER_SIZE], b"1"),
            1,
        );
        state.failures = 5;
        state.failed_at_ms = 1_000_000;
        assert_eq!(state.remaining_ms(1_010_000), 20_000);
        // A clock set back waits the whole time.
        assert_eq!(state.remaining_ms(10), 30_000);
    }
}
