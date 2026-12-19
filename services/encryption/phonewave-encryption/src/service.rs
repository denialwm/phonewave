//! The service: it unlocks the key at boot or with the PIN (through TrustZone
//! Gatekeeper and KeyMint where available), keeps it for the rest of the boot,
//! seals it again when the PIN changes, and supports an optional 48-digit
//! recovery key independent of TrustZone.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::fscrypt::{self, IDENTIFIER_SIZE, KEY_SIZE};
use crate::protocol::{
    HARDWARE_KEYMINT, HAS_PIN, HAS_RECOVERY, HELD, Op, Reply, Request, SET_UP, TRUSTZONE, UNLOCKED,
};
use crate::store::{self, KeyMintLayer, State, Store};
use crate::tee::{self, NONCE_SIZE, TeeError, TeeProvider, UnixTee};
use crate::{mount_point, random};

/// Exists while the phone has the key's folders but not the key: Denial and
/// the session's services read it before they touch the person's home.
pub const LOCKED_MARKER: &str = "/run/phonewave-encryption/locked";

/// Made beside the locked marker once the key opens the folders in this
/// boot: `phonewave-encryption-unlocked.path` then runs what waited for them.
pub const UNLOCKED_NAME: &str = "unlocked";

/// The key in memory, kept out of swap.
struct Held(Box<Zeroizing<[u8; KEY_SIZE]>>);

impl Held {
    fn new(key: &[u8; KEY_SIZE]) -> Self {
        let held = Box::new(Zeroizing::new(*key));
        // SAFETY: the pointer and length describe the boxed key, which lives as long as `held`.
        unsafe {
            libc::mlock(held.as_ptr().cast(), KEY_SIZE);
            libc::madvise(
                held.as_ptr() as *mut libc::c_void,
                KEY_SIZE,
                libc::MADV_DONTDUMP,
            );
        }
        Self(held)
    }
}

/// Who asked: the peer's credentials and, for a reset, a check of its
/// account password.
pub trait Caller {
    fn uid(&self) -> u32;
    /// Whether `password` is the caller's account password; Err when PAM
    /// cannot answer.
    fn password_matches(&self, password: &[u8]) -> Result<bool, String>;
}

/// Filesystem fscrypt operations, abstracted so unit tests run without root.
pub trait FscryptOps {
    fn key_present(
        &self,
        filesystem: &Path,
        identifier: &[u8; IDENTIFIER_SIZE],
    ) -> io::Result<bool>;
    fn add_key(&self, filesystem: &Path, key: &[u8; KEY_SIZE])
    -> io::Result<[u8; IDENTIFIER_SIZE]>;
    fn remove_key(&self, filesystem: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()>;
    fn probe(&self, directory: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()>;
}

pub struct KernelFscrypt;

impl FscryptOps for KernelFscrypt {
    fn key_present(
        &self,
        filesystem: &Path,
        identifier: &[u8; IDENTIFIER_SIZE],
    ) -> io::Result<bool> {
        fscrypt::key_present(filesystem, identifier)
    }

    fn add_key(
        &self,
        filesystem: &Path,
        key: &[u8; KEY_SIZE],
    ) -> io::Result<[u8; IDENTIFIER_SIZE]> {
        fscrypt::add_key(filesystem, key)
    }

    fn remove_key(&self, filesystem: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
        fscrypt::remove_key(filesystem, identifier)
    }

    fn probe(&self, directory: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
        probe(directory, identifier)
    }
}

pub struct Service<T: TeeProvider = UnixTee, F: FscryptOps = KernelFscrypt> {
    store: Store,
    marker: PathBuf,
    held: Option<Held>,
    tee: T,
    fscrypt: F,
    /// This boot's ID, to tell a later boot from this one.
    boot: String,
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_owned())
        .unwrap_or_default()
}

fn reply(status: i32) -> Reply {
    Reply {
        status,
        wait_ms: 0,
        flags: 0,
        pin_length: 0,
    }
}

fn reply_from_tee(error: &TeeError) -> Reply {
    let (status, wait_ms) = tee::error_to_reply(error);
    Reply {
        status,
        wait_ms,
        ..reply(status)
    }
}

impl Service<UnixTee, KernelFscrypt> {
    pub fn new(store: Store, marker: impl Into<PathBuf>) -> Self {
        Self::with_backends(store, marker, UnixTee::default(), KernelFscrypt)
    }
}

struct SealedResult {
    sealed: store::Sealed,
    created_blob: Option<Vec<u8>>,
}

impl<T: TeeProvider, F: FscryptOps> Service<T, F> {
    pub fn with_backends(store: Store, marker: impl Into<PathBuf>, tee: T, fscrypt: F) -> Self {
        Self {
            store,
            marker: marker.into(),
            held: None,
            tee,
            fscrypt,
            boot: boot_id(),
        }
    }

    #[cfg(test)]
    fn on_boot(mut self, boot: &str) -> Self {
        self.boot = boot.to_owned();
        self
    }

    /// The PIN unlocked the key through TrustZone: once that happens in a
    /// later boot than the move into TrustZone, the seal from before the move
    /// is no longer needed.
    fn confirm_tee(&self, state: &mut State) -> io::Result<()> {
        if !self.store.has_pre_tee_backup()
            || state.pre_tee_boot.as_deref() == Some(self.boot.as_str())
        {
            return Ok(());
        }
        self.store.remove_pre_tee_backup()?;
        state.pre_tee_boot = None;
        self.store.save(state)?;
        eprintln!(
            "phonewave-encryption: TrustZone unlocked the key after a restart; the seal from before is gone"
        );
        Ok(())
    }

    /// A key sealed with the PIN alone moves into TrustZone at an unlock,
    /// as Denial moves the PIN into Gatekeeper: Gatekeeper must already hold
    /// that PIN. The unlock stands whatever happens here.
    fn move_to_tee(&mut self, state: State, key: &[u8; KEY_SIZE], pin: &[u8]) {
        match self.reseal(state, key, pin) {
            Ok(done) if done.status == 0 => {
                eprintln!("phonewave-encryption: the key moved into TrustZone");
            }
            Ok(refused) => eprintln!(
                "phonewave-encryption: the key stays sealed with the PIN alone for now (status {})",
                refused.status
            ),
            Err(error) => eprintln!(
                "phonewave-encryption: the key stays sealed with the PIN alone for now: {error}"
            ),
        }
    }

    fn present(&self, state: &State) -> io::Result<bool> {
        let identifier = state.identifier()?;
        for filesystem in &state.filesystems {
            if !self.fscrypt.key_present(filesystem, &identifier)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn mark(&self, locked: bool) -> io::Result<()> {
        if locked {
            if let Some(directory) = self.marker.parent() {
                fs::create_dir_all(directory)?;
            }
            fs::write(&self.marker, b"")
        } else {
            match fs::remove_file(&self.marker) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        }
    }

    /// Gives the filesystems the key and keeps it.
    fn release(&mut self, state: &State, key: &[u8; KEY_SIZE]) -> io::Result<()> {
        let identifier = state.identifier()?;
        for filesystem in &state.filesystems {
            if self.fscrypt.add_key(filesystem, key)? != identifier {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the sealed key is not the folders' key",
                ));
            }
        }
        self.held = Some(Held::new(key));
        self.mark(false)?;
        self.opened()
    }

    /// Says the key opened the folders, for what waits for them.
    fn opened(&self) -> io::Result<()> {
        fs::write(self.marker.with_file_name(UNLOCKED_NAME), b"")
    }

    /// At start: unlocks by itself while the PIN is off, else marks the home
    /// locked until the PIN comes.
    pub fn start(&mut self) -> io::Result<()> {
        let Some(state) = self.store.load()? else {
            return self.mark(false);
        };
        if self.present(&state)? {
            self.mark(false)?;
            return self.opened();
        }
        if !state.key.pin && state.key.keymint.is_none() {
            if let Some(key) = store::open(&state.key, &state.identifier, b"")? {
                return self.release(&state, &key);
            }
        }
        self.mark(true)
    }

    /// The flags and the PIN's length every reply carries.
    pub fn status(&self) -> (u32, u32) {
        let trustzone = if self.tee.available() { TRUSTZONE } else { 0 };
        let Ok(Some(state)) = self.store.load() else {
            return (trustzone, 0);
        };
        let mut flags = SET_UP | trustzone;
        if self.present(&state).unwrap_or(false) {
            flags |= UNLOCKED;
        }
        if state.key.pin {
            flags |= HAS_PIN;
        }
        if self.held.is_some() {
            flags |= HELD;
        }
        if state.recovery.is_some() {
            flags |= HAS_RECOVERY;
        }
        if state.key.keymint.is_some() {
            flags |= HARDWARE_KEYMINT;
        }
        (flags, if state.key.pin { state.pin_length } else { 0 })
    }

    /// Opens a software-sealed key with `secret`, counting a wrong one.
    fn prove_software(
        &self,
        state: &mut State,
        secret: &[u8],
        now_ms: u64,
    ) -> io::Result<Result<Zeroizing<[u8; KEY_SIZE]>, Reply>> {
        let waiting = state.remaining_ms(now_ms);
        if waiting > 0 {
            return Ok(Err(Reply {
                status: -libc::EAGAIN,
                wait_ms: waiting.min(u64::from(u32::MAX)) as u32,
                ..reply(-libc::EAGAIN)
            }));
        }
        if let Some(key) = store::open(&state.key, &state.identifier, secret)? {
            if state.failures != 0 {
                state.failures = 0;
                state.failed_at_ms = 0;
                self.store.save(state)?;
            }
            return Ok(Ok(key));
        }
        state.failures = state.failures.saturating_add(1);
        state.failed_at_ms = now_ms;
        self.store.save(state)?;
        Ok(Err(Reply {
            status: -libc::EACCES,
            wait_ms: state.remaining_ms(now_ms).min(u64::from(u32::MAX)) as u32,
            ..reply(-libc::EACCES)
        }))
    }

    /// Unwraps a KeyMint + Argon2id sealed key using a fresh Gatekeeper token.
    /// Automatically upgrades the KeyMint key blob if the TA reports
    /// `KEY_REQUIRES_UPGRADE` (`-ESTALE`).
    fn open_keymint(
        &self,
        state: &mut State,
        gk_pin: &[u8],
        argon_pin: &[u8],
    ) -> io::Result<Result<Zeroizing<[u8; KEY_SIZE]>, Reply>> {
        let Some(km) = state.key.keymint.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing keymint metadata",
            ));
        };
        let nonce: [u8; NONCE_SIZE] = km
            .nonce
            .as_slice()
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid keymint nonce"))?;
        // Verify with TrustZone Gatekeeper before opening a KeyMint decrypt
        // operation:
        // 1. Wrong PINs are counted and throttled by Gatekeeper directly without
        //    opening a KeyMint operation.
        // 2. On Qualcomm keymaster64 (SM8550), BEGIN(DECRYPT) on a USER_SECURE_ID
        //    key requires Gatekeeper to have unlocked the user's in-TEE secret at
        //    least once since boot; otherwise BEGIN returns -26.
        let verified = match self.tee.gatekeeper_verify(0, gk_pin) {
            Ok(verified) => verified,
            Err(error) => {
                if !matches!(error, TeeError::AuthRejected | TeeError::Throttled(_)) {
                    eprintln!("phonewave-encryption: {error}");
                }
                return Ok(Err(reply_from_tee(&error)));
            }
        };
        if verified.sid != km.sid {
            eprintln!(
                "phonewave-encryption: Gatekeeper secure ID does not match sealed KeyMint key (use recovery key or reset PIN)"
            );
            return Ok(Err(reply(-libc::ENODEV)));
        }

        let aad = store::keymint_associated(&state.identifier);

        let opened =
            match self
                .tee
                .keymint_open(&km.key_blob, &nonce, &aad, &state.key.sealed, gk_pin)
            {
                Ok(inner) => Ok(inner),
                Err(TeeError::KeyRequiresUpgrade) => match self
                    .tee
                    .keymint_upgrade_key(&km.key_blob)
                {
                    Ok(Some(upgraded)) => {
                        if let Some(layer) = state.key.keymint.as_mut() {
                            layer.key_blob = upgraded.clone();
                        }
                        self.store.save(state)?;
                        self.tee
                            .keymint_open(&upgraded, &nonce, &aad, &state.key.sealed, gk_pin)
                    }
                    Ok(None) => Err(TeeError::KeyRequiresUpgrade),
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };

        let inner_ct = match opened {
            Ok(inner) => inner,
            Err(error) => {
                eprintln!("phonewave-encryption: {error}");
                return Ok(Err(reply_from_tee(&error)));
            }
        };

        match store::open_inner(&state.key, &state.identifier, &inner_ct, argon_pin)? {
            Some(key) => {
                if state.failures != 0 {
                    state.failures = 0;
                    state.failed_at_ms = 0;
                    self.store.save(state)?;
                }
                Ok(Ok(key))
            }
            None => Ok(Err(reply(-libc::EACCES))),
        }
    }

    /// Seals `key` under Argon2id(`secret`), wrapped in KeyMint AES-256-GCM
    /// bound to TrustZone Gatekeeper whenever `secret` is non-empty and the
    /// hardware TEE sockets are available.
    ///
    /// Returns `(sealed, generated_blob)` where `generated_blob` is `Some`
    /// only when a brand-new KeyMint key blob was generated for cleanup if
    /// saving the state file fails.
    fn seal_for_secret(
        &self,
        key: &[u8; KEY_SIZE],
        identifier: &[u8],
        secret: &[u8],
        existing_km: Option<&KeyMintLayer>,
    ) -> io::Result<Result<SealedResult, Reply>> {
        if !secret.is_empty() && existing_km.is_some() && !self.tee.available() {
            // A key sealed in TrustZone never falls back to the PIN alone
            // because KeyMint did not start this boot.
            eprintln!(
                "phonewave-encryption: the key is sealed in TrustZone, but KeyMint is not here"
            );
            return Ok(Err(reply(-libc::ENODEV)));
        }
        if secret.is_empty() || !self.tee.available() {
            return Ok(Ok(SealedResult {
                sealed: store::seal(key, identifier, secret)?,
                created_blob: None,
            }));
        }

        let verified = match self.tee.gatekeeper_verify(0, secret) {
            Ok(verified) => verified,
            Err(error) => {
                if !matches!(error, TeeError::AuthRejected | TeeError::Throttled(_)) {
                    eprintln!("phonewave-encryption: {error}");
                }
                return Ok(Err(reply_from_tee(&error)));
            }
        };
        let active_sid = verified.sid;

        let (mut key_blob, generated_new) = match existing_km {
            Some(km) if km.sid == active_sid => (km.key_blob.clone(), false),
            _ => match self.tee.keymint_generate_key(active_sid) {
                Ok(blob) => (blob, true),
                Err(error) => {
                    eprintln!("phonewave-encryption: {error}");
                    return Ok(Err(reply_from_tee(&error)));
                }
            },
        };

        let mut inner = store::seal(key, identifier, secret)?;
        let aad = store::keymint_associated(identifier);

        let wrapped = match self
            .tee
            .keymint_seal(&key_blob, &aad, &inner.sealed, secret)
        {
            Ok(pair) => Ok(pair),
            Err(TeeError::KeyRequiresUpgrade) if !generated_new => {
                match self.tee.keymint_upgrade_key(&key_blob) {
                    Ok(Some(upgraded)) => {
                        key_blob = upgraded;
                        self.tee
                            .keymint_seal(&key_blob, &aad, &inner.sealed, secret)
                    }
                    Ok(None) => Err(TeeError::KeyRequiresUpgrade),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };

        let (km_nonce, outer_ct) = match wrapped {
            Ok(pair) => pair,
            Err(error) => {
                if generated_new {
                    let _ = self.tee.keymint_delete_key(&key_blob);
                }
                if !matches!(error, TeeError::AuthRejected | TeeError::Throttled(_)) {
                    eprintln!("phonewave-encryption: {error}");
                }
                return Ok(Err(reply_from_tee(&error)));
            }
        };

        inner.sealed = outer_ct;
        inner.keymint = Some(KeyMintLayer {
            sid: active_sid,
            key_blob: key_blob.clone(),
            nonce: km_nonce.to_vec(),
        });
        let created_blob = generated_new.then_some(key_blob);
        Ok(Ok(SealedResult {
            sealed: inner,
            created_blob,
        }))
    }

    fn reseal(
        &mut self,
        mut state: State,
        key: &[u8; KEY_SIZE],
        secret: &[u8],
    ) -> io::Result<Reply> {
        let old_blob = state.key.keymint.as_ref().map(|km| km.key_blob.clone());
        let SealedResult {
            sealed,
            created_blob,
        } = match self.seal_for_secret(
            key,
            &state.identifier,
            secret,
            state.key.keymint.as_ref(),
        )? {
            Ok(result) => result,
            Err(refused) => return Ok(refused),
        };
        let new_blob = sealed.keymint.as_ref().map(|km| km.key_blob.clone());
        if old_blob.is_none() && new_blob.is_some() {
            // Preserve the pre-TrustZone software seal until confirmed after reboot.
            self.store.backup_pre_tee()?;
            state.pre_tee_boot = Some(self.boot.clone());
        }
        state.key = sealed;
        state.pin_length = secret.len() as u32;
        state.failures = 0;
        state.failed_at_ms = 0;
        if let Err(error) = self.store.save(&state) {
            if let Some(blob) = created_blob {
                let _ = self.tee.keymint_delete_key(&blob);
            }
            return Err(error);
        }
        if let Some(old) = old_blob {
            if new_blob.as_deref() != Some(old.as_slice()) {
                let _ = self.tee.keymint_delete_key(&old);
            }
        }
        if !self.present(&state)? || self.held.is_none() {
            self.release(&state, key)?;
        }
        Ok(reply(0))
    }

    fn setup(&mut self, caller: &dyn Caller, secret: &[u8]) -> io::Result<Reply> {
        if caller.uid() != 0 {
            return Ok(reply(-libc::EPERM));
        }
        if self.store.load()?.is_some() {
            return Ok(reply(-libc::EEXIST));
        }
        fs::create_dir_all(self.store.directory())?;
        let filesystem = mount_point(self.store.directory())?;
        let key = Zeroizing::new(random::<KEY_SIZE>()?);
        let identifier = self.fscrypt.add_key(&filesystem, &key)?;
        if let Err(error) = self.fscrypt.probe(self.store.directory(), &identifier) {
            let _ = self.fscrypt.remove_key(&filesystem, &identifier);
            return Err(error);
        }
        let SealedResult {
            sealed,
            created_blob,
        } = match self.seal_for_secret(&key, &identifier, secret, None)? {
            Ok(result) => result,
            // Where the phone has TrustZone and it does not take the key,
            // nothing is set up: the PIN alone is no seal to call
            // encryption on such a phone, and the person decides.
            Err(refused) => {
                eprintln!(
                    "phonewave-encryption: TrustZone refused the first seal (status {})",
                    refused.status
                );
                let _ = self.fscrypt.remove_key(&filesystem, &identifier);
                return Ok(reply(-libc::EKEYREJECTED));
            }
        };
        let state = Store::new_state(&identifier, &filesystem, sealed, secret.len() as u32);
        if let Err(error) = self.store.save(&state) {
            if let Some(blob) = created_blob {
                let _ = self.tee.keymint_delete_key(&blob);
            }
            let _ = self.fscrypt.remove_key(&filesystem, &identifier);
            return Err(error);
        }
        self.held = Some(Held::new(&key));
        self.mark(false)?;
        Ok(reply(0))
    }

    fn recover(&mut self, mut state: State, input: &[u8], now_ms: u64) -> io::Result<Reply> {
        let Some(recovery) = state.recovery.as_ref() else {
            return Ok(reply(-libc::ENOENT));
        };
        let waiting = state.remaining_ms(now_ms);
        if waiting > 0 {
            return Ok(Reply {
                status: -libc::EAGAIN,
                wait_ms: waiting.min(u64::from(u32::MAX)) as u32,
                ..reply(-libc::EAGAIN)
            });
        }
        let opened = match store::normalize_recovery_key(input) {
            Some(digits) => store::open_recovery(recovery, &state.identifier, &digits)?,
            None => None,
        };
        if let Some(key) = opened {
            if state.failures != 0 {
                state.failures = 0;
                state.failed_at_ms = 0;
                self.store.save(&state)?;
            }
            self.release(&state, &key)?;
            return Ok(reply(0));
        }
        state.failures = state.failures.saturating_add(1);
        state.failed_at_ms = now_ms;
        self.store.save(&state)?;
        Ok(Reply {
            status: -libc::EACCES,
            wait_ms: state.remaining_ms(now_ms).min(u64::from(u32::MAX)) as u32,
            ..reply(-libc::EACCES)
        })
    }

    fn reseal_tee(
        &mut self,
        caller: &dyn Caller,
        mut state: State,
        pin: &[u8],
        now_ms: u64,
    ) -> io::Result<Reply> {
        if caller.uid() != 0 {
            return Ok(reply(-libc::EPERM));
        }
        if pin.is_empty() {
            return Ok(reply(-libc::EINVAL));
        }
        if !self.tee.available() {
            return Ok(reply(-libc::ENODEV));
        }
        let key = if state.key.keymint.is_none() {
            // Migrating an existing software seal: prove the PIN against it
            // (or accept empty secret when PIN was off) before resealing.
            let secret: &[u8] = if state.key.pin { pin } else { b"" };
            match self.prove_software(&mut state, secret, now_ms)? {
                Ok(key) => key,
                Err(refused) => return Ok(refused),
            }
        } else if let Some(held) = self.held.as_ref() {
            // Already unlocked (e.g. via recovery key after TrustZone loss):
            // root may reseal the held key under a fresh Gatekeeper + KeyMint key.
            Zeroizing::new(**held.0)
        } else {
            match self.open_keymint(&mut state, pin, pin)? {
                Ok(key) => key,
                Err(refused) => return Ok(refused),
            }
        };

        // Keep the pre-TrustZone seal intact until TrustZone unlocks the key
        // in a later boot.
        self.store.backup_pre_tee()?;
        state.pre_tee_boot = Some(self.boot.clone());

        let old_blob = state.key.keymint.as_ref().map(|km| km.key_blob.clone());
        let SealedResult {
            sealed,
            created_blob,
        } = match self.seal_for_secret(&key, &state.identifier, pin, None)? {
            Ok(result) => result,
            Err(refused) => return Ok(refused),
        };
        let new_blob = sealed.keymint.as_ref().map(|km| km.key_blob.clone());
        state.key = sealed;
        state.pin_length = pin.len() as u32;
        state.failures = 0;
        state.failed_at_ms = 0;
        if let Err(error) = self.store.save(&state) {
            if let Some(blob) = created_blob {
                let _ = self.tee.keymint_delete_key(&blob);
            }
            return Err(error);
        }
        if let Some(old) = old_blob {
            if new_blob.as_deref() != Some(old.as_slice()) {
                let _ = self.tee.keymint_delete_key(&old);
            }
        }
        if !self.present(&state)? || self.held.is_none() {
            self.release(&state, &key)?;
        }
        Ok(reply(0))
    }

    /// Whether the next PIN could seal the key now: where TrustZone is
    /// here, KeyMint makes and drops a key bound to the seal's secure user
    /// ID. A PIN set with the account password gives Gatekeeper a new ID, and
    /// the seal must follow it before the phone restarts, so Denial asks this
    /// before Gatekeeper changes anything.
    fn check(&self, state: &State) -> Reply {
        if !self.tee.available() {
            return reply(if state.key.keymint.is_some() {
                -libc::ENODEV
            } else {
                0
            });
        }
        // The probe key is never used; any non-zero ID makes the TA build a
        // real key when the seal is not in TrustZone yet.
        let sid = state.key.keymint.as_ref().map_or(1, |km| km.sid);
        match self.tee.keymint_generate_key(sid) {
            Ok(blob) => {
                let _ = self.tee.keymint_delete_key(&blob);
                reply(0)
            }
            Err(error) => {
                eprintln!("phonewave-encryption: KeyMint cannot seal now: {error}");
                reply_from_tee(&error)
            }
        }
    }

    fn set_recovery(
        &mut self,
        caller: &dyn Caller,
        mut state: State,
        input: &[u8],
    ) -> io::Result<Reply> {
        if caller.uid() != 0 {
            return Ok(reply(-libc::EPERM));
        }
        if input.is_empty() {
            state.recovery = None;
            self.store.save(&state)?;
            return Ok(reply(0));
        }
        let Some(key) = self.held.as_ref().map(|held| Zeroizing::new(**held.0)) else {
            return Ok(reply(-libc::ENOKEY));
        };
        let Some(digits) = store::normalize_recovery_key(input) else {
            return Ok(reply(-libc::EINVAL));
        };
        state.recovery = Some(store::seal_recovery(&key, &state.identifier, &digits)?);
        self.store.save(&state)?;
        Ok(reply(0))
    }

    /// Answers one request. `now_ms` is wall-clock time, for the waits.
    pub fn handle(
        &mut self,
        request: &Request,
        caller: &dyn Caller,
        now_ms: u64,
    ) -> io::Result<Reply> {
        let mut answer = match request.op {
            Op::Status => reply(0),
            Op::Setup => self.setup(caller, &request.first)?,
            Op::Unlock
            | Op::Change
            | Op::Reset
            | Op::Recover
            | Op::ResealTee
            | Op::SetRecovery
            | Op::Check => {
                match self.store.load()? {
                    None => reply(-libc::ENOENT),
                    Some(mut state) => match request.op {
                        Op::Unlock => {
                            let in_tee = state.key.keymint.is_some();
                            let opened = if in_tee {
                                self.open_keymint(&mut state, &request.first, &request.first)?
                            } else {
                                self.prove_software(&mut state, &request.first, now_ms)?
                            };
                            match opened {
                                Ok(key) => {
                                    self.release(&state, &key)?;
                                    if in_tee {
                                        if let Err(error) = self.confirm_tee(&mut state) {
                                            eprintln!("phonewave-encryption: {error}");
                                        }
                                    } else if state.key.pin && self.tee.available() {
                                        self.move_to_tee(state, &key, &request.first);
                                    }
                                    reply(0)
                                }
                                Err(refused) => refused,
                            }
                        }
                        Op::Change => {
                            let opened = if state.key.keymint.is_some() {
                                // When hardware Gatekeeper is active, Denial updates Gatekeeper
                                // to `second` (under the same SID) before calling Change, so
                                // Gatekeeper verifies `second` while Argon2id verifies `first`.
                                // If `second` is empty (PIN off), Gatekeeper still holds `first`.
                                let gk_pin = if request.second.is_empty() {
                                    &request.first
                                } else {
                                    &request.second
                                };
                                self.open_keymint(&mut state, gk_pin, &request.first)?
                            } else {
                                self.prove_software(&mut state, &request.first, now_ms)?
                            };
                            match opened {
                                Ok(key) => self.reseal(state, &key, &request.second)?,
                                Err(refused) => refused,
                            }
                        }
                        Op::Reset => {
                            match self.held.as_ref().map(|held| Zeroizing::new(**held.0)) {
                                None => reply(-libc::ENOKEY),
                                Some(key) => match caller.password_matches(&request.first) {
                                    Ok(true) => self.reseal(state, &key, &request.second)?,
                                    Ok(false) => reply(-libc::EACCES),
                                    Err(error) => {
                                        eprintln!("phonewave-encryption: {error}");
                                        reply(-libc::EIO)
                                    }
                                },
                            }
                        }
                        Op::Recover => self.recover(state, &request.first, now_ms)?,
                        Op::ResealTee => self.reseal_tee(caller, state, &request.first, now_ms)?,
                        Op::SetRecovery => self.set_recovery(caller, state, &request.first)?,
                        Op::Check => self.check(&state),
                        Op::Status | Op::Setup => unreachable!(),
                    },
                }
            }
        };
        (answer.flags, answer.pin_length) = self.status();
        Ok(answer)
    }
}

/// Proves the filesystem takes the key: an encrypted folder, a file
/// written and read back through it.
fn probe(directory: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let probe = directory.join("probe");
    let _ = fs::remove_dir_all(&probe);
    fs::DirBuilder::new().mode(0o700).create(&probe)?;
    let result = (|| {
        fscrypt::set_policy(&probe, identifier)?;
        if fscrypt::policy(&probe)? != Some(*identifier) {
            return Err(io::Error::other("the probe folder kept another policy"));
        }
        let written = random::<4096>()?;
        fs::write(probe.join("probe"), written)?;
        if fs::read(probe.join("probe"))? != written {
            return Err(io::Error::other("the probe file read back different"));
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&probe);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};

    use crate::tee::{HAT_SIZE, VerifiedToken};

    struct TestCaller {
        uid: u32,
        password: Vec<u8>,
    }

    impl Caller for TestCaller {
        fn uid(&self) -> u32 {
            self.uid
        }

        fn password_matches(&self, password: &[u8]) -> Result<bool, String> {
            Ok(password == self.password.as_slice())
        }
    }

    #[derive(Default)]
    struct MockFscryptState {
        keys: HashMap<[u8; IDENTIFIER_SIZE], [u8; KEY_SIZE]>,
    }

    #[derive(Clone, Default)]
    struct MockFscrypt(Rc<RefCell<MockFscryptState>>);

    impl MockFscrypt {
        fn id_for(key: &[u8; KEY_SIZE]) -> [u8; IDENTIFIER_SIZE] {
            let mut id = [0u8; IDENTIFIER_SIZE];
            id.copy_from_slice(&key[..IDENTIFIER_SIZE]);
            id
        }

        fn clear_keys(&self) {
            self.0.borrow_mut().keys.clear();
        }
    }

    impl FscryptOps for MockFscrypt {
        fn key_present(
            &self,
            _filesystem: &Path,
            identifier: &[u8; IDENTIFIER_SIZE],
        ) -> io::Result<bool> {
            Ok(self.0.borrow().keys.contains_key(identifier))
        }

        fn add_key(
            &self,
            _filesystem: &Path,
            key: &[u8; KEY_SIZE],
        ) -> io::Result<[u8; IDENTIFIER_SIZE]> {
            let id = Self::id_for(key);
            self.0.borrow_mut().keys.insert(id, *key);
            Ok(id)
        }

        fn remove_key(
            &self,
            _filesystem: &Path,
            identifier: &[u8; IDENTIFIER_SIZE],
        ) -> io::Result<()> {
            self.0.borrow_mut().keys.remove(identifier);
            Ok(())
        }

        fn probe(&self, _directory: &Path, _identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
            Ok(())
        }
    }

    struct MockTeeInner {
        available: bool,
        gk_pin: Vec<u8>,
        gk_sid: u64,
        gk_failures: u32,
        /// SIDs unlocked in TEE RAM since boot (models Qualcomm keymaster64's
        /// per-user secret table populated by Gatekeeper enroll/verify).
        unlocked_sids: HashSet<u64>,
        next_blob_id: u32,
        /// blob_bytes -> (sid, aes_key, needs_upgrade)
        blobs: HashMap<Vec<u8>, (u64, [u8; 32], bool)>,
        deleted_blobs: Vec<Vec<u8>>,
        upgraded_count: usize,
        fail_generate: bool,
    }

    #[derive(Clone)]
    struct MockTee(Rc<RefCell<MockTeeInner>>);

    impl MockTee {
        fn new(pin: &[u8], sid: u64) -> Self {
            Self(Rc::new(RefCell::new(MockTeeInner {
                available: true,
                gk_pin: pin.to_vec(),
                gk_sid: sid,
                gk_failures: 0,
                unlocked_sids: HashSet::new(),
                next_blob_id: 1,
                blobs: HashMap::new(),
                deleted_blobs: Vec::new(),
                upgraded_count: 0,
                fail_generate: false,
            })))
        }

        fn reboot(&self) {
            self.0.borrow_mut().unlocked_sids.clear();
        }

        fn change_gk_pin(&self, new_pin: &[u8]) {
            let mut inner = self.0.borrow_mut();
            inner.gk_pin = new_pin.to_vec();
            inner.gk_failures = 0;
            let sid = inner.gk_sid;
            inner.unlocked_sids.insert(sid);
        }

        fn reset_gk_pin(&self, new_pin: &[u8], new_sid: u64) {
            let mut inner = self.0.borrow_mut();
            inner.gk_pin = new_pin.to_vec();
            inner.gk_sid = new_sid;
            inner.gk_failures = 0;
            inner.unlocked_sids.insert(new_sid);
        }

        fn wipe_tee(&self) {
            let mut inner = self.0.borrow_mut();
            inner.blobs.clear();
            inner.unlocked_sids.clear();
            inner.gk_sid += 1000;
            inner.gk_pin = b"lost".to_vec();
        }

        fn mark_all_blobs_stale(&self) {
            for entry in self.0.borrow_mut().blobs.values_mut() {
                entry.2 = true;
            }
        }
    }

    impl TeeProvider for MockTee {
        fn available(&self) -> bool {
            self.0.borrow().available
        }

        fn gatekeeper_verify(&self, challenge: u64, pin: &[u8]) -> Result<VerifiedToken, TeeError> {
            let mut inner = self.0.borrow_mut();
            if inner.gk_failures >= 5 {
                return Err(TeeError::Throttled(30_000));
            }
            if pin != inner.gk_pin.as_slice() {
                inner.gk_failures += 1;
                if inner.gk_failures >= 5 {
                    return Err(TeeError::Throttled(30_000));
                }
                return Err(TeeError::AuthRejected);
            }
            inner.gk_failures = 0;
            let sid = inner.gk_sid;
            inner.unlocked_sids.insert(sid);
            let mut hat = Zeroizing::new([0u8; HAT_SIZE]);
            hat[1..9].copy_from_slice(&challenge.to_le_bytes());
            hat[9..17].copy_from_slice(&inner.gk_sid.to_le_bytes());
            hat[25..29].copy_from_slice(&[0, 0, 0, 1]);
            hat[37] = 0x42;
            Ok(VerifiedToken {
                sid: inner.gk_sid,
                token: hat,
            })
        }

        fn keymint_generate_key(&self, sid: u64) -> Result<Vec<u8>, TeeError> {
            let mut inner = self.0.borrow_mut();
            if inner.fail_generate {
                return Err(TeeError::Failed(
                    "generate_key failed: status=-5 km=-49".into(),
                ));
            }
            let id = inner.next_blob_id;
            inner.next_blob_id += 1;
            let blob = format!("km-blob-{id}").into_bytes();
            let mut key = [0u8; 32];
            key[0..4].copy_from_slice(&id.to_le_bytes());
            key[4..12].copy_from_slice(&sid.to_le_bytes());
            inner.blobs.insert(blob.clone(), (sid, key, false));
            Ok(blob)
        }

        fn keymint_upgrade_key(&self, key_blob: &[u8]) -> Result<Option<Vec<u8>>, TeeError> {
            let mut inner = self.0.borrow_mut();
            let Some(&(sid, key, stale)) = inner.blobs.get(key_blob) else {
                return Err(TeeError::Failed("unknown blob".into()));
            };
            if !stale {
                return Ok(None);
            }
            let id = inner.next_blob_id;
            inner.next_blob_id += 1;
            let upgraded = format!("km-upgraded-{id}").into_bytes();
            inner.blobs.insert(upgraded.clone(), (sid, key, false));
            inner.upgraded_count += 1;
            Ok(Some(upgraded))
        }

        fn keymint_delete_key(&self, key_blob: &[u8]) -> Result<(), TeeError> {
            let mut inner = self.0.borrow_mut();
            inner.blobs.remove(key_blob);
            inner.deleted_blobs.push(key_blob.to_vec());
            Ok(())
        }

        fn keymint_seal(
            &self,
            key_blob: &[u8],
            aad: &[u8],
            plaintext: &[u8],
            pin: &[u8],
        ) -> Result<([u8; NONCE_SIZE], Vec<u8>), TeeError> {
            let (sid, key, stale, unlocked) = {
                let inner = self.0.borrow();
                let &(sid, key, stale) = inner
                    .blobs
                    .get(key_blob)
                    .ok_or_else(|| TeeError::Failed("unknown blob".into()))?;
                (sid, key, stale, inner.unlocked_sids.contains(&sid))
            };
            if !unlocked {
                return Err(TeeError::AuthRejected);
            }
            if stale {
                return Err(TeeError::KeyRequiresUpgrade);
            }
            let verified = self.gatekeeper_verify(77, pin)?;
            if verified.sid != sid {
                return Err(TeeError::AuthRejected);
            }
            let nonce = random::<NONCE_SIZE>().unwrap();
            let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
            let ct = cipher
                .encrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: plaintext,
                        aad,
                    },
                )
                .unwrap();
            Ok((nonce, ct))
        }

        fn keymint_open(
            &self,
            key_blob: &[u8],
            nonce: &[u8; NONCE_SIZE],
            aad: &[u8],
            ciphertext: &[u8],
            pin: &[u8],
        ) -> Result<Zeroizing<Vec<u8>>, TeeError> {
            let (sid, key, stale, unlocked) = {
                let inner = self.0.borrow();
                let &(sid, key, stale) = inner
                    .blobs
                    .get(key_blob)
                    .ok_or_else(|| TeeError::Failed("unknown blob".into()))?;
                (sid, key, stale, inner.unlocked_sids.contains(&sid))
            };
            if !unlocked {
                return Err(TeeError::AuthRejected);
            }
            if stale {
                return Err(TeeError::KeyRequiresUpgrade);
            }
            let verified = self.gatekeeper_verify(88, pin)?;
            if verified.sid != sid {
                return Err(TeeError::AuthRejected);
            }
            let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
            let pt = cipher
                .decrypt(
                    Nonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .map_err(|_| TeeError::BadCiphertext)?;
            Ok(Zeroizing::new(pt))
        }
    }

    fn req(op: Op, first: &[u8], second: &[u8]) -> Request {
        Request {
            op,
            first: Zeroizing::new(first.to_vec()),
            second: Zeroizing::new(second.to_vec()),
        }
    }

    #[test]
    fn reseal_unlock_upgrade_change_reset_and_recover() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let marker = dir.path().join("locked");
        let unlocked = dir.path().join(UNLOCKED_NAME);
        let fs = MockFscrypt::default();
        let tee = MockTee::new(b"123456", 0xaa11bb22cc33dd44);
        let root = TestCaller {
            uid: 0,
            password: b"account-pw".to_vec(),
        };
        let user = TestCaller {
            uid: 1000,
            password: b"account-pw".to_vec(),
        };

        // 1. Seed a legacy v1 software-only state (matching aston before migration).
        let disk_key = [0x5au8; KEY_SIZE];
        let id = fs.add_key(Path::new("/"), &disk_key).unwrap();
        let sw_sealed = store::seal_with(&disk_key, &id, b"123456", 64, 1).unwrap();
        let store = Store::at(&state_dir);
        store
            .save(&Store::new_state(&id, Path::new("/"), sw_sealed, 6))
            .unwrap();

        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        svc.start().unwrap();
        assert_eq!(svc.status().0 & HARDWARE_KEYMINT, 0);

        // 2. Reseal in place under TrustZone KeyMint + Gatekeeper; wrong PIN rejected.
        let r = svc
            .handle(&req(Op::ResealTee, b"000000", b""), &root, 1000)
            .unwrap();
        assert_eq!(r.status, -libc::EACCES);
        assert!(!Store::at(&state_dir).has_pre_tee_backup());

        let r = svc
            .handle(&req(Op::ResealTee, b"123456", b""), &root, 2000)
            .unwrap();
        assert_eq!(r.status, 0);
        assert_ne!(r.flags & HARDWARE_KEYMINT, 0);
        assert_ne!(r.flags & HELD, 0);
        assert!(Store::at(&state_dir).has_pre_tee_backup());

        // 3. Configure optional 48-digit recovery key.
        let recovery_key = store::generate_recovery_key().unwrap();
        let r = svc
            .handle(
                &req(Op::SetRecovery, recovery_key.as_bytes(), b""),
                &root,
                3000,
            )
            .unwrap();
        assert_eq!(r.status, 0);
        assert_ne!(r.flags & HAS_RECOVERY, 0);

        // 4. Simulate cold reboot: clear fscrypt keys AND TEE in-RAM auth table.
        fs.clear_keys();
        tee.reboot();
        assert!(unlocked.exists());
        std::fs::remove_file(&unlocked).unwrap();
        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        svc.start().unwrap();
        assert!(marker.exists());
        assert!(!unlocked.exists());
        assert_eq!(svc.status().0 & UNLOCKED, 0);

        // Wrong PINs rejected and throttled by TEE.
        for _ in 0..4 {
            let r = svc
                .handle(&req(Op::Unlock, b"999999", b""), &user, 4000)
                .unwrap();
            assert_eq!(r.status, -libc::EACCES);
        }
        let r = svc
            .handle(&req(Op::Unlock, b"999999", b""), &user, 4000)
            .unwrap();
        assert_eq!(r.status, -libc::EAGAIN);
        assert_eq!(r.wait_ms, 30_000);

        // Clear mock throttle, mark blob stale to test automatic KeyMint UPGRADE_KEY!
        tee.0.borrow_mut().gk_failures = 0;
        tee.mark_all_blobs_stale();
        let r = svc
            .handle(&req(Op::Unlock, b"123456", b""), &user, 5000)
            .unwrap();
        assert_eq!(r.status, 0);
        assert!(!marker.exists());
        assert!(unlocked.exists());
        assert_ne!(r.flags & UNLOCKED, 0);
        assert_eq!(tee.0.borrow().upgraded_count, 1);

        // 5. PIN change: Denial updates Gatekeeper first (same SID), then calls Change.
        tee.change_gk_pin(b"654321");
        // Wrong old PIN fails Argon2id even though Gatekeeper accepted new PIN.
        let r = svc
            .handle(&req(Op::Change, b"111111", b"654321"), &user, 6000)
            .unwrap();
        assert_eq!(r.status, -libc::EACCES);
        let r = svc
            .handle(&req(Op::Change, b"123456", b"654321"), &user, 6000)
            .unwrap();
        assert_eq!(r.status, 0);

        // 6. Account-password reset: Gatekeeper gets a new SID, Reset creates a new KeyMint
        // key for the new SID and deletes the old KeyMint key blob.
        tee.reset_gk_pin(b"777777", 0x9988776655443322);
        let r = svc
            .handle(&req(Op::Reset, b"wrong-pw", b"777777"), &user, 7000)
            .unwrap();
        assert_eq!(r.status, -libc::EACCES);
        let r = svc
            .handle(&req(Op::Reset, b"account-pw", b"777777"), &user, 7000)
            .unwrap();
        assert_eq!(r.status, 0);
        assert!(!tee.0.borrow().deleted_blobs.is_empty());

        // Cold reboot and verify new PIN unlocks.
        fs.clear_keys();
        tee.reboot();
        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        svc.start().unwrap();
        assert_eq!(
            svc.handle(&req(Op::Unlock, b"777777", b""), &user, 8000)
                .unwrap()
                .status,
            0
        );

        // 7. Simulate TrustZone state wipe after reboot: PIN unlock fails,
        // 48-digit recovery key unlocks without touching TrustZone!
        fs.clear_keys();
        tee.wipe_tee();
        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        svc.start().unwrap();
        assert_ne!(
            svc.handle(&req(Op::Unlock, b"777777", b""), &user, 9000)
                .unwrap()
                .status,
            0
        );
        let r = svc
            .handle(&req(Op::Recover, recovery_key.as_bytes(), b""), &root, 9000)
            .unwrap();
        assert_eq!(r.status, 0);
        assert!(!marker.exists());
        assert_ne!(r.flags & UNLOCKED, 0);
        assert_ne!(r.flags & HELD, 0);

        // Re-enroll fresh Gatekeeper identity and reseal held key under TrustZone.
        tee.reset_gk_pin(b"246810", 0x1122334455667788);
        let r = svc
            .handle(&req(Op::ResealTee, b"246810", b""), &root, 10_000)
            .unwrap();
        assert_eq!(r.status, 0);
        fs.clear_keys();
        tee.reboot();
        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        svc.start().unwrap();
        assert_eq!(
            svc.handle(&req(Op::Unlock, b"246810", b""), &user, 11_000)
                .unwrap()
                .status,
            0
        );
    }

    #[test]
    fn check_and_no_fallback_from_trustzone() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let marker = dir.path().join("locked");
        let fs = MockFscrypt::default();
        let tee = MockTee::new(b"123456", 0x51d0_51d0);
        let root = TestCaller {
            uid: 0,
            password: b"account-pw".to_vec(),
        };
        let user = TestCaller {
            uid: 1000,
            password: b"account-pw".to_vec(),
        };
        let check = |svc: &mut Service<MockTee, MockFscrypt>| {
            svc.handle(&req(Op::Check, b"", b""), &user, 0).unwrap()
        };
        let mut svc =
            Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone());
        assert_eq!(check(&mut svc).status, -libc::ENOENT);
        // TrustZone is said before anything is set up: setup asks without it.
        let r = svc.handle(&req(Op::Status, b"", b""), &user, 0).unwrap();
        assert_eq!(r.flags, TRUSTZONE);
        let r = svc
            .handle(&req(Op::Setup, b"123456", b""), &root, 0)
            .unwrap();
        assert_eq!(r.status, 0);
        assert_ne!(r.flags & HARDWARE_KEYMINT, 0);

        // KeyMint can seal: the probe key goes again.
        assert_eq!(check(&mut svc).status, 0);
        assert_eq!(tee.0.borrow().blobs.len(), 1);

        // KeyMint fails: Denial hears it before Gatekeeper changes.
        tee.0.borrow_mut().fail_generate = true;
        assert_eq!(check(&mut svc).status, -libc::EIO);
        tee.0.borrow_mut().fail_generate = false;

        // KeyMint did not start this boot: a PIN set with the account
        // password keeps the TrustZone seal rather than the PIN alone.
        tee.0.borrow_mut().available = false;
        assert_eq!(check(&mut svc).status, -libc::ENODEV);
        let r = svc.handle(&req(Op::Status, b"", b""), &user, 0).unwrap();
        assert_eq!(r.flags & TRUSTZONE, 0);
        let before = fs::read(state_dir.join("state")).unwrap();
        let r = svc
            .handle(&req(Op::Reset, b"account-pw", b"777777"), &user, 0)
            .unwrap();
        assert_eq!(r.status, -libc::ENODEV);
        assert_ne!(r.flags & HARDWARE_KEYMINT, 0);
        assert_eq!(fs::read(state_dir.join("state")).unwrap(), before);
    }

    #[test]
    fn a_pin_seal_moves_into_trustzone_and_the_old_one_goes_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let marker = dir.path().join("locked");
        let fs = MockFscrypt::default();
        let tee = MockTee::new(b"123456", 0x7ee5_7ee5);
        let user = TestCaller {
            uid: 1000,
            password: b"account-pw".to_vec(),
        };
        // A key sealed with the PIN alone, from before TrustZone.
        let disk_key = [0x3cu8; KEY_SIZE];
        let id = fs.add_key(Path::new("/"), &disk_key).unwrap();
        let sealed = store::seal_with(&disk_key, &id, b"123456", 64, 1).unwrap();
        let store = Store::at(&state_dir);
        store
            .save(&Store::new_state(&id, Path::new("/"), sealed, 6))
            .unwrap();
        let unlock = |boot: &str| {
            fs.clear_keys();
            let mut svc =
                Service::with_backends(Store::at(&state_dir), &marker, tee.clone(), fs.clone())
                    .on_boot(boot);
            svc.start().unwrap();
            svc.handle(&req(Op::Unlock, b"123456", b""), &user, 0)
                .unwrap()
        };

        // The unlock moves the key into TrustZone and keeps the seal from before.
        let r = unlock("one");
        assert_eq!(r.status, 0);
        assert_ne!(r.flags & HARDWARE_KEYMINT, 0);
        assert!(store.has_pre_tee_backup());

        // TrustZone opening it in the same boot proves nothing about a restart.
        assert_eq!(unlock("one").status, 0);
        assert!(store.has_pre_tee_backup());

        // After a restart it does, and the seal from before goes.
        tee.reboot();
        assert_eq!(unlock("two").status, 0);
        assert!(!store.has_pre_tee_backup());
        assert!(store.load().unwrap().unwrap().pre_tee_boot.is_none());
    }

    #[test]
    fn the_first_seal_is_refused_when_trustzone_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let marker = dir.path().join("locked");
        // Gatekeeper holds another PIN.
        let tee = MockTee::new(b"999999", 0x5e7_05e7);
        let root = TestCaller {
            uid: 0,
            password: b"account-pw".to_vec(),
        };
        let fscrypt = MockFscrypt::default();
        let mut svc = Service::with_backends(Store::at(&state_dir), &marker, tee, fscrypt.clone());
        let r = svc
            .handle(&req(Op::Setup, b"123456", b""), &root, 0)
            .unwrap();
        assert_eq!(r.status, -libc::EKEYREJECTED);
        assert_eq!(r.flags & SET_UP, 0);
        assert!(fscrypt.0.borrow().keys.is_empty());
        assert!(Store::at(&state_dir).load().unwrap().is_none());
    }
}
