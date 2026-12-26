//! What comes in while the phone is locked.
//!
//! The message store is in `store/`, a folder under the key of the person's
//! PIN where the phone encrypts its data (phonewave-encryption), so dmail
//! cannot open it before the PIN. Until then each received SMS, status
//! report, MMS notice and ended call is sealed to the inbox key and written
//! to `inbox/`, a file each, as it comes: the modem acks an SMS once it is
//! taken, so memory alone would lose it to a restart. The public half of the
//! key lies beside the store, `inbox.pub`; only the secret half, kept in the
//! store, opens the files. At the unlock they go into the store in the order
//! they came (see `crate::locked`) and the files go.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crypto_box::aead::OsRng;
use crypto_box::{KEY_SIZE, PublicKey, SecretKey};

use crate::daemon::log;

/// The public half, beside the store.
const PUBLIC: &str = "inbox.pub";
/// The secret half, in the store.
const SECRET: &str = "inbox.key";
/// The sealed files, beside the store.
const FOLDER: &str = "inbox";
const SEALED: &str = "sealed";
/// A file the key does not open keeps its contents under this extension.
const UNOPENED: &str = "unopened";
/// The first octet of every event: the format's version. The second is the
/// slot of the SIM it came to, which version 1 lacks.
const VERSION: u8 = 2;

/// What would have gone into the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A received TPDU: a message or a part of one, or a part of
    /// application data.
    Pdu { tpdu: Vec<u8>, arrived: i64 },
    /// An MMS notice from a WAP push that came in one SMS.
    Notice {
        transaction_id: String,
        location: String,
        sender: String,
        size: Option<u64>,
        arrived: i64,
        expires: i64,
    },
    /// A status report's outcome for a sent part.
    Report {
        recipient: String,
        reference: u8,
        outcome: String,
    },
    /// A call that ended: when it started, connected and ended.
    Call {
        number: String,
        incoming: bool,
        outcome: String,
        times: (i64, i64, i64),
    },
}

impl Event {
    fn encode(&self, slot: u8) -> Vec<u8> {
        let mut out = vec![VERSION, slot];
        match self {
            Event::Pdu { tpdu, arrived } => {
                out.push(1);
                out.extend(arrived.to_le_bytes());
                put(&mut out, tpdu);
            }
            Event::Notice {
                transaction_id,
                location,
                sender,
                size,
                arrived,
                expires,
            } => {
                out.push(2);
                for text in [transaction_id, location, sender] {
                    put(&mut out, text.as_bytes());
                }
                match size {
                    Some(size) => {
                        out.push(1);
                        out.extend(size.to_le_bytes());
                    }
                    None => out.push(0),
                }
                out.extend(arrived.to_le_bytes());
                out.extend(expires.to_le_bytes());
            }
            Event::Report {
                recipient,
                reference,
                outcome,
            } => {
                out.push(3);
                put(&mut out, recipient.as_bytes());
                out.push(*reference);
                put(&mut out, outcome.as_bytes());
            }
            Event::Call {
                number,
                incoming,
                outcome,
                times,
            } => {
                out.push(4);
                put(&mut out, number.as_bytes());
                out.push(u8::from(*incoming));
                put(&mut out, outcome.as_bytes());
                for time in [times.0, times.1, times.2] {
                    out.extend(time.to_le_bytes());
                }
            }
        }
        out
    }

    /// The event, and the slot of the SIM it came to; 0 where unknown.
    fn decode(bytes: &[u8]) -> Option<(u8, Self)> {
        let mut r = Reader(bytes);
        let slot = match r.octet()? {
            1 => 0,
            VERSION => r.octet()?,
            _ => return None,
        };
        let event = match r.octet()? {
            1 => {
                let arrived = r.i64()?;
                let tpdu = r.bytes()?.to_vec();
                Event::Pdu { tpdu, arrived }
            }
            2 => {
                let transaction_id = r.text()?;
                let location = r.text()?;
                let sender = r.text()?;
                let size = match r.octet()? {
                    0 => None,
                    1 => Some(r.i64()? as u64),
                    _ => return None,
                };
                let arrived = r.i64()?;
                let expires = r.i64()?;
                Event::Notice {
                    transaction_id,
                    location,
                    sender,
                    size,
                    arrived,
                    expires,
                }
            }
            3 => {
                let recipient = r.text()?;
                let reference = r.octet()?;
                let outcome = r.text()?;
                Event::Report {
                    recipient,
                    reference,
                    outcome,
                }
            }
            4 => {
                let number = r.text()?;
                let incoming = match r.octet()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let outcome = r.text()?;
                let times = (r.i64()?, r.i64()?, r.i64()?);
                Event::Call {
                    number,
                    incoming,
                    outcome,
                    times,
                }
            }
            _ => return None,
        };
        r.0.is_empty().then_some((slot, event))
    }
}

/// Bytes after their length.
fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(taken)
    }

    fn octet(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = u32::from_le_bytes(self.take(4)?.try_into().ok()?);
        self.take(len as usize)
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
}

/// Where what comes in goes while the phone is locked.
pub struct Inbox {
    folder: PathBuf,
    key: Option<PublicKey>,
    /// What came with no key to seal it to, as before the first unlock under
    /// a dmail that makes one: lost if dmail stops before the unlock.
    held: Vec<(u8, Event)>,
    count: u32,
}

impl Inbox {
    /// The inbox beside the store in `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        let key = fs::read(state_dir.join(PUBLIC))
            .ok()
            .and_then(|bytes| <[u8; KEY_SIZE]>::try_from(bytes.as_slice()).ok())
            .map(PublicKey::from_bytes);
        if key.is_none() {
            log("no inbox key yet: what comes before the PIN is kept in memory");
        }
        Self {
            folder: state_dir.join(FOLDER),
            key,
            held: Vec::new(),
            count: 0,
        }
    }

    /// Seals an event of the SIM in `slot` to a file of its own, or holds it
    /// in memory when there is no key or the file cannot be written.
    pub fn keep(&mut self, slot: u8, event: Event) {
        if let Some(key) = self.key.clone() {
            match self.seal(&key, &event.encode(slot)) {
                Ok(()) => return,
                Err(e) => log(format!("sealing what came in: {e}; kept in memory")),
            }
        }
        self.held.push((slot, event));
    }

    fn seal(&mut self, key: &PublicKey, event: &[u8]) -> io::Result<()> {
        let sealed = key
            .seal(&mut OsRng, event)
            .map_err(|_| io::Error::other("the key did not seal"))?;
        fs::create_dir_all(&self.folder)?;
        // Sorted by name in the order they came: the time, then a count for
        // two in the same nanosecond.
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        self.count += 1;
        let name = format!(
            "{:012}{:09}-{:06}",
            since.as_secs(),
            since.subsec_nanos(),
            self.count
        );
        write_synced(&self.folder.join(format!("{name}.{SEALED}")), &sealed)?;
        File::open(&self.folder)?.sync_all()
    }

    /// What came with no file to keep it.
    pub fn held(&self) -> &[(u8, Event)] {
        &self.held
    }
}

/// Writes a file whole or not at all.
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = path.with_extension("part");
    let mut file = File::create(&part)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&part, path)
}

/// The secret half of the inbox key, from the store in `store_dir`; made the
/// first time. Its public half is written beside the store in `state_dir`,
/// where dmail reads it while the phone is locked.
pub fn secret(store_dir: &Path, state_dir: &Path) -> io::Result<SecretKey> {
    let path = store_dir.join(SECRET);
    let secret = match fs::read(&path) {
        Ok(bytes) => {
            let bytes = <[u8; KEY_SIZE]>::try_from(bytes.as_slice()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, format!("{SECRET}: not a key"))
            })?;
            SecretKey::from_bytes(bytes)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let secret = SecretKey::generate(&mut OsRng);
            write_synced(&path, &secret.to_bytes())?;
            secret
        }
        Err(e) => return Err(e),
    };
    let public = secret.public_key();
    let public_path = state_dir.join(PUBLIC);
    if fs::read(&public_path).ok().as_deref() != Some(public.as_bytes().as_slice()) {
        write_synced(&public_path, public.as_bytes())?;
    }
    Ok(secret)
}

/// The sealed files beside the store in `state_dir`, in the order they
/// came, each with its event and the slot of the SIM it came to. A file the key does not open, sealed to a key
/// the store no longer has, is set aside as `.unopened`.
pub fn sealed(state_dir: &Path, secret: &SecretKey) -> Vec<(PathBuf, u8, Event)> {
    let Ok(entries) = fs::read_dir(state_dir.join(FOLDER)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|e| e == SEALED))
        .collect();
    paths.sort();
    let mut events = Vec::new();
    for path in paths {
        let opened = fs::read(&path).ok().and_then(|bytes| {
            let plain = secret.unseal(&bytes).ok()?;
            Event::decode(&plain)
        });
        match opened {
            Some((slot, event)) => events.push((path, slot, event)),
            None => {
                log(format!(
                    "{}: the inbox key does not open it",
                    path.display()
                ));
                if let Err(e) = fs::rename(&path, path.with_extension(UNOPENED)) {
                    log(format!("{}: {e}", path.display()));
                }
            }
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events() -> Vec<Event> {
        vec![
            Event::Pdu {
                tpdu: vec![4, 11, 0x91],
                arrived: 1_700_000_000,
            },
            Event::Notice {
                transaction_id: "T1".into(),
                location: "http://mmsc/1".into(),
                sender: "+3900".into(),
                size: Some(51_000),
                arrived: 5,
                expires: 6,
            },
            Event::Notice {
                transaction_id: "T2".into(),
                location: String::new(),
                sender: "+3901".into(),
                size: None,
                arrived: -1,
                expires: i64::MAX,
            },
            Event::Report {
                recipient: "+3902".into(),
                reference: 200,
                outcome: "delivered".into(),
            },
            Event::Call {
                number: String::new(),
                incoming: true,
                outcome: "missed".into(),
                times: (10, 0, 30),
            },
        ]
    }

    #[test]
    fn events_come_back_as_they_went() {
        for event in events() {
            let bytes = event.encode(2);
            assert_eq!(Event::decode(&bytes), Some((2, event.clone())));
            // As a dmail that kept no slot sealed it.
            let mut older = bytes.clone();
            older.remove(1);
            older[0] = 1;
            assert_eq!(Event::decode(&older), Some((0, event.clone())));
            assert_eq!(Event::decode(&bytes[..bytes.len() - 1]), None);
            let mut longer = bytes.clone();
            longer.push(0);
            assert_eq!(Event::decode(&longer), None);
            let mut newer = bytes;
            newer[0] = VERSION + 1;
            assert_eq!(Event::decode(&newer), None);
        }
    }

    #[test]
    fn sealed_files_open_in_order_with_the_secret_half_only() {
        let state = tempfile::tempdir().unwrap();
        let store = state.path().join("store");
        fs::create_dir(&store).unwrap();
        let secret = super::secret(&store, state.path()).unwrap();
        assert_eq!(
            fs::read(store.join(SECRET)).unwrap(),
            secret.to_bytes().to_vec()
        );
        // Made once: a second call takes the same key.
        assert_eq!(
            super::secret(&store, state.path()).unwrap().to_bytes(),
            secret.to_bytes()
        );

        let mut inbox = Inbox::new(state.path());
        for event in events() {
            inbox.keep(1, event);
        }
        assert!(inbox.held().is_empty());
        let files = fs::read_dir(state.path().join(FOLDER)).unwrap().count();
        assert_eq!(files, events().len());
        for entry in fs::read_dir(state.path().join(FOLDER)).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.windows(5).any(|w| w == b"+3900"));
        }

        let opened: Vec<(u8, Event)> = sealed(state.path(), &secret)
            .into_iter()
            .map(|(_, slot, event)| (slot, event))
            .collect();
        let kept: Vec<_> = events().into_iter().map(|event| (1, event)).collect();
        assert_eq!(opened, kept);

        let other = SecretKey::generate(&mut OsRng);
        assert!(sealed(state.path(), &other).is_empty());
        let unopened = fs::read_dir(state.path().join(FOLDER))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == UNOPENED)
            })
            .count();
        assert_eq!(unopened, events().len());
        assert!(sealed(state.path(), &secret).is_empty());
    }

    #[test]
    fn with_no_key_events_stay_in_memory() {
        let state = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::new(state.path());
        for event in events() {
            inbox.keep(1, event);
        }
        let kept: Vec<_> = events().into_iter().map(|event| (1, event)).collect();
        assert_eq!(inbox.held(), kept.as_slice());
        assert!(!state.path().join(FOLDER).exists());
    }
}
