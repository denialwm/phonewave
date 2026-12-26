//! The phone's lock. Where the phone encrypts its data, the message store's
//! folder is under the key of the person's PIN (phonewave-encryption names
//! it in its folders.d), so after a restart it stays closed until the PIN.
//! dmail starts all the same, as calls and SMS come in before anyone
//! unlocks: with an empty store that seals what comes in (`sms::inbox`).
//! phonewave-encryption reloads dmail once the PIN opened the key; dmail
//! then opens the store, takes in what came, and tells apps.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::Mutex;

use crate::bus::{Bus, now};
use crate::config;
use crate::daemon::{log, port_data};
use crate::sms::inbox::{self, Event};
use crate::sms::pdu::{self, Tpdu};
use crate::sms::store::Store;

/// Present while the phone waits for the PIN after a start.
pub const LOCKED: &str = "/run/phonewave-encryption/locked";

const DATABASE: &str = "messages.db";

pub fn is_locked() -> bool {
    Path::new(LOCKED).exists()
}

/// What apps hear once the store takes in what came.
#[derive(Debug, PartialEq, Eq)]
pub enum News {
    Received(u64, String),
    Changed(u64, String),
    CallLogged(u64),
}

/// Opens the message store in `state_dir`: moves an older dmail's files into
/// its folder, makes the inbox key the first time and takes in what came
/// while the phone was locked, `held` then the sealed files; then forgets
/// the MMS files of messages gone and fails messages cut off while sending.
pub fn open(state_dir: &Path, held: &[(u8, Event)]) -> Result<(Store, Vec<News>), String> {
    let dir = state_dir.join(config::STORE);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let moved = move_old(state_dir, &dir).map_err(|e| format!("moving the store: {e}"))?;
    let store = Store::open(&dir.join(DATABASE)).map_err(|e| format!("message store: {e}"))?;
    if moved {
        let from = state_dir.join("mms");
        let to = dir.join("mms");
        let parts = store
            .move_parts(&from.to_string_lossy(), &to.to_string_lossy())
            .map_err(|e| format!("message store: {e}"))?;
        log(format!(
            "moved the message store into {} ({parts} MMS parts)",
            dir.display()
        ));
    }
    let mut store = store;
    let secret = inbox::secret(&dir, state_dir).map_err(|e| format!("inbox key: {e}"))?;
    let mut news = Vec::new();
    for (slot, event) in held {
        merge(&mut store, *slot, event, &mut news).map_err(|e| format!("message store: {e}"))?;
    }
    for (path, slot, event) in inbox::sealed(state_dir, &secret) {
        merge(&mut store, slot, &event, &mut news).map_err(|e| format!("message store: {e}"))?;
        if let Err(e) = fs::remove_file(&path) {
            log(format!("{}: {e}", path.display()));
        }
    }
    let stale = store
        .flush_stale_parts(now())
        .map_err(|e| format!("message store: {e}"))?;
    news.extend(stale.into_iter().map(|(id, peer)| News::Received(id, peer)));
    crate::mms::sweep(&store, &dir.join("mms"));
    let unsent = store
        .fail_unsent()
        .map_err(|e| format!("message store: {e}"))?;
    if !unsent.is_empty() {
        log(format!(
            "{} messages were cut off while sending",
            unsent.len()
        ));
    }
    Ok((store, news))
}

/// An older dmail kept the store and the MMS parts in `state_dir` itself.
/// Moves them into the store's folder `dir`; true if there were any.
fn move_old(state_dir: &Path, dir: &Path) -> io::Result<bool> {
    if !state_dir.join(DATABASE).exists() || dir.join(DATABASE).exists() {
        return Ok(false);
    }
    // The database with its journal and copies kept before schema steps.
    for entry in fs::read_dir(state_dir)? {
        let name = entry?.file_name();
        if name.to_string_lossy().starts_with(DATABASE) {
            fs::rename(state_dir.join(&name), dir.join(&name))?;
        }
    }
    let mms = state_dir.join("mms");
    if mms.exists() {
        fs::rename(&mms, dir.join("mms"))?;
    }
    Ok(true)
}

/// Takes one event that came to the SIM in `slot` while the phone was locked
/// into the store, as it would have gone then.
fn merge(store: &mut Store, slot: u8, event: &Event, news: &mut Vec<News>) -> rusqlite::Result<()> {
    match event {
        Event::Pdu { tpdu, arrived } => match pdu::decode(tpdu) {
            Ok(Tpdu::Deliver(m)) => {
                if let Some((id, peer)) = store.receive(tpdu, &m, slot, *arrived)? {
                    news.push(News::Received(id, peer));
                }
            }
            Ok(Tpdu::PortData(p)) => port_data(store, tpdu, &p, *arrived),
            Ok(Tpdu::StatusReport(r)) => {
                if let Some(outcome) = r.outcome()
                    && let Some((id, state)) =
                        store.report(&r.recipient, r.reference, outcome, slot)?
                {
                    news.push(News::Changed(id, state));
                }
            }
            Err(e) => log(format!("undecodable SMS from while locked: {e}")),
        },
        Event::Notice {
            transaction_id,
            location,
            sender,
            size,
            arrived,
            expires,
        } => {
            store.mms_notice(transaction_id, location, sender, *size, *arrived, *expires)?;
        }
        Event::Report {
            recipient,
            reference,
            outcome,
        } => {
            if let Some((id, state)) = store.report(recipient, *reference, outcome, slot)? {
                news.push(News::Changed(id, state));
            }
        }
        Event::Call {
            number,
            incoming,
            outcome,
            times,
        } => {
            if let Some(id) = store.log_call(number, *incoming, outcome, slot, *times)? {
                news.push(News::CallLogged(id));
            }
        }
    }
    Ok(())
}

/// After the PIN: opens the store in place of the locked one and tells apps
/// what came meanwhile. True when it opened.
pub fn unlock(shared: &Mutex<Store>, state_dir: &Path, bus: &Bus) -> bool {
    let mut store = shared.lock().unwrap();
    if !store.is_locked() {
        return false;
    }
    if is_locked() {
        log("reloaded while the phone still waits for the PIN");
        return false;
    }
    let (opened, news) = match open(state_dir, store.held()) {
        Ok(opened) => opened,
        Err(e) => {
            log(format!("opening the message store after the PIN: {e}"));
            return false;
        }
    };
    *store = opened;
    drop(store);
    log(format!(
        "the PIN opened the message store; {} news from while locked",
        news.len()
    ));
    for item in news {
        match item {
            News::Received(id, peer) => bus.message_received(id, &peer),
            News::Changed(id, state) => bus.message_changed(id, &state),
            News::CallLogged(id) => bus.call_logged(id),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sms::inbox::Inbox;
    use crate::sms::pdu::Deliver;

    /// An SMS-DELIVER from +12345678901 with the text "hellohello".
    fn deliver() -> Vec<u8> {
        let mut tpdu = vec![
            0x04, 11, 0x91, 0x21, 0x43, 0x65, 0x87, 0x09, 0xf1, 0x00, 0x00,
        ];
        // 2026-12-20 10:00:00 UTC, semi-octets swapped.
        tpdu.extend_from_slice(&[0x62, 0x21, 0x02, 0x01, 0x00, 0x00, 0x00]);
        tpdu.push(10);
        let septets = crate::sms::gsm7::encode("hellohello").unwrap();
        tpdu.extend(crate::sms::gsm7::pack(&[], &septets));
        tpdu
    }

    fn decoded(tpdu: &[u8]) -> Deliver {
        match pdu::decode(tpdu).unwrap() {
            Tpdu::Deliver(m) => m,
            other => panic!("not a deliver: {other:?}"),
        }
    }

    #[test]
    fn an_old_store_moves_and_what_came_locked_is_merged() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path();
        // An older dmail's layout: the store beside the settings, a part.
        let old = Store::open(&state.join(DATABASE)).unwrap();
        let old_mms = state.join("mms");
        fs::create_dir_all(old_mms.join("t1")).unwrap();
        fs::write(old_mms.join("t1/0"), b"picture").unwrap();
        let mut old = old;
        old.mms_notice("T1", "http://m/", "+3900", None, 0, i64::MAX)
            .unwrap();
        let part = (
            "image/jpeg".to_string(),
            "a.jpg".to_string(),
            old_mms.join("t1/0").to_string_lossy().into_owned(),
            7,
        );
        old.mms_fetched("T1", "+3900", "", 1, 10, &[part]).unwrap();
        drop(old);
        fs::write(state.join("speakerphone"), b"1").unwrap();

        let (store, news) = open(state, &[]).unwrap();
        assert!(news.is_empty());
        assert!(!state.join(DATABASE).exists());
        assert!(state.join("store").join(DATABASE).exists());
        assert!(state.join("speakerphone").exists());
        let (paths, _) = store.mms_kept().unwrap();
        let moved = state.join("store/mms/t1/0");
        assert_eq!(paths, vec![moved.to_string_lossy().into_owned()]);
        assert_eq!(fs::read(&moved).unwrap(), b"picture");
        assert!(state.join("inbox.pub").exists());
        assert!(state.join("store/inbox.key").exists());
        drop(store);

        // A locked start: what comes in is sealed, the store stays empty.
        let mut locked = Store::locked(Inbox::new(state)).unwrap();
        let tpdu = deliver();
        assert_eq!(
            locked.receive(&tpdu, &decoded(&tpdu), 2, 500).unwrap(),
            None
        );
        assert_eq!(
            locked
                .log_call("+3901", true, "missed", 2, (600, 0, 620))
                .unwrap(),
            None
        );
        assert!(locked.conversations(false).unwrap().is_empty());
        assert!(locked.held().is_empty());
        // The network resent it before the ack: kept twice, stored once.
        locked.receive(&tpdu, &decoded(&tpdu), 2, 501).unwrap();

        let (store, news) = open(state, locked.held()).unwrap();
        let [News::Received(message, peer), News::CallLogged(call)] = news.as_slice() else {
            panic!("news: {news:?}");
        };
        assert_eq!(peer, "+12345678901");
        let listed = store.messages(peer, i64::MAX, 10).unwrap();
        assert_eq!(listed.len(), 1);
        let (id, outgoing, ref text, ..) = listed[0];
        assert_eq!(
            (id, outgoing, text.as_str()),
            (*message, false, "hellohello")
        );
        assert_eq!(store.call_log(0, 10).unwrap()[0].0, *call);
        assert_eq!(store.call_log_slots(0, 10).unwrap(), [(*call, 2)]);
        assert_eq!(
            store.message_slots(peer, i64::MAX, 10).unwrap(),
            [(*message, 2)]
        );
        assert_eq!(
            fs::read_dir(state.join("inbox")).unwrap().count(),
            0,
            "merged files go"
        );
    }

    #[test]
    fn with_no_key_yet_what_came_is_merged_from_memory() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path();
        let mut locked = Store::locked(Inbox::new(state)).unwrap();
        locked.log_call("", true, "missed", 1, (1, 0, 2)).unwrap();
        assert_eq!(locked.held().len(), 1);
        let (_, news) = open(state, locked.held()).unwrap();
        assert!(matches!(news.as_slice(), [News::CallLogged(_)]));
    }
}
