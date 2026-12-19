//! The service: it unlocks the key at boot or with the PIN, keeps it for
//! the rest of the boot, and seals it again when the PIN changes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::fscrypt::{self, IDENTIFIER_SIZE, KEY_SIZE};
use crate::protocol::{HAS_PIN, HELD, Op, Reply, Request, SET_UP, UNLOCKED};
use crate::store::{self, State, Store};
use crate::{mount_point, random};

/// Exists while the phone has the key's folders but not the key: Denial and
/// the session's services read it before they touch the person's home.
pub const LOCKED_MARKER: &str = "/run/phonewave-encryption/locked";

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

pub struct Service {
    store: Store,
    marker: PathBuf,
    held: Option<Held>,
}

fn reply(status: i32) -> Reply {
    Reply {
        status,
        wait_ms: 0,
        flags: 0,
        pin_length: 0,
    }
}

impl Service {
    pub fn new(store: Store, marker: impl Into<PathBuf>) -> Self {
        Self {
            store,
            marker: marker.into(),
            held: None,
        }
    }

    fn present(state: &State) -> io::Result<bool> {
        let identifier = state.identifier()?;
        for filesystem in &state.filesystems {
            if !fscrypt::key_present(filesystem, &identifier)? {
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
            if fscrypt::add_key(filesystem, key)? != identifier {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the sealed key is not the folders' key",
                ));
            }
        }
        self.held = Some(Held::new(key));
        self.mark(false)
    }

    /// At start: unlocks by itself while the PIN is off, else marks the home
    /// locked until the PIN comes.
    pub fn start(&mut self) -> io::Result<()> {
        let Some(state) = self.store.load()? else {
            return self.mark(false);
        };
        if Self::present(&state)? {
            return self.mark(false);
        }
        if !state.key.pin {
            if let Some(key) = store::open(&state.key, &state.identifier, b"")? {
                return self.release(&state, &key);
            }
        }
        self.mark(true)
    }

    /// The flags and the PIN's length every reply carries.
    pub fn status(&self) -> (u32, u32) {
        let Ok(Some(state)) = self.store.load() else {
            return (0, 0);
        };
        let mut flags = SET_UP;
        if Self::present(&state).unwrap_or(false) {
            flags |= UNLOCKED;
        }
        if state.key.pin {
            flags |= HAS_PIN;
        }
        if self.held.is_some() {
            flags |= HELD;
        }
        (flags, if state.key.pin { state.pin_length } else { 0 })
    }

    /// Opens the key with `secret`, counting a wrong one.
    fn prove(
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

    fn reseal(
        &mut self,
        mut state: State,
        key: &[u8; KEY_SIZE],
        secret: &[u8],
    ) -> io::Result<Reply> {
        state.key = store::seal(key, &state.identifier, secret)?;
        state.pin_length = secret.len() as u32;
        state.failures = 0;
        state.failed_at_ms = 0;
        self.store.save(&state)?;
        if !Self::present(&state)? || self.held.is_none() {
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
        let identifier = fscrypt::add_key(&filesystem, &key)?;
        if let Err(error) = probe(self.store.directory(), &identifier) {
            let _ = fscrypt::remove_key(&filesystem, &identifier);
            return Err(error);
        }
        let state = Store::new_state(
            &identifier,
            &filesystem,
            store::seal(&key, &identifier, secret)?,
            secret.len() as u32,
        );
        self.store.save(&state)?;
        self.held = Some(Held::new(&key));
        self.mark(false)?;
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
            Op::Unlock | Op::Change | Op::Reset => match self.store.load()? {
                None => reply(-libc::ENOENT),
                Some(mut state) => match request.op {
                    Op::Unlock => match self.prove(&mut state, &request.first, now_ms)? {
                        Ok(key) => {
                            self.release(&state, &key)?;
                            reply(0)
                        }
                        Err(refused) => refused,
                    },
                    Op::Change => match self.prove(&mut state, &request.first, now_ms)? {
                        Ok(key) => self.reseal(state, &key, &request.second)?,
                        Err(refused) => refused,
                    },
                    _ => match self.held.as_ref().map(|held| Zeroizing::new(**held.0)) {
                        None => reply(-libc::ENOKEY),
                        Some(key) => match caller.password_matches(&request.first) {
                            Ok(true) => self.reseal(state, &key, &request.second)?,
                            Ok(false) => reply(-libc::EACCES),
                            Err(error) => {
                                eprintln!("phonewave-encryption: {error}");
                                reply(-libc::EIO)
                            }
                        },
                    },
                },
            },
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
