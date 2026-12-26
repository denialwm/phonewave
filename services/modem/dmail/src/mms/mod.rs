//! MMS: the WAP push that announces a message, the message's encoding, and
//! fetching it from the carrier's MMSC. See the MMS section of DESIGN.md.

pub mod fetch;
pub mod http;
pub mod pdu;
pub mod wsp;

/// The WDP port of WAP push (WAP-259).
pub const WAP_PUSH_PORT: u16 = 2948;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::daemon::log;
use crate::sms::store::Store;

/// Where fetched messages' parts are kept, a directory each: in the store's
/// folder, so under the PIN's key with the messages.
pub fn dir() -> PathBuf {
    Path::new(crate::config::STATE_DIR)
        .join(crate::config::STORE)
        .join("mms")
}

/// Removes the directories of messages that are gone: those no part names
/// and no notice still to fetch owns.
/// Nothing while the store is locked: it is empty, and names no part.
pub fn sweep(store: &Store, base: &Path) {
    if store.is_locked() {
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let (paths, pending) = match store.mms_kept() {
        Ok(kept) => kept,
        Err(e) => return log(format!("MMS files: {e}")),
    };
    let keep: HashSet<PathBuf> = paths
        .iter()
        .filter_map(|p| Path::new(p).parent().map(Path::to_path_buf))
        .chain(pending.iter().map(|t| fetch::dir_for(base, t)))
        .collect();
    let mut removed = 0;
    for e in entries.flatten() {
        let path = e.path();
        if !keep.contains(&path) && fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        log(format!("MMS files: removed {removed} deleted message(s)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweeps_only_deleted_messages() {
        let base = std::env::temp_dir().join(format!("dmail-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (kept, gone, fetching) = (
            fetch::dir_for(&base, "T1"),
            fetch::dir_for(&base, "T2"),
            fetch::dir_for(&base, "T3"),
        );
        for d in [&kept, &gone, &fetching] {
            fs::create_dir_all(d).unwrap();
        }
        let file = kept.join("0-a.jpg").display().to_string();
        let mut store = Store::in_memory().unwrap();
        for t in ["T1", "T2", "T3"] {
            store
                .mms_notice(t, "http://m/", "+15550001111", None, 0, i64::MAX)
                .unwrap();
        }
        let part = ("image/jpeg".to_owned(), "a.jpg".to_owned(), file, 1);
        let (first, _) = store
            .mms_fetched("T1", "+15550001111", "", 1, 1, &[part.clone(), part])
            .unwrap();
        let rows = store.conversation_parts("+15550001111").unwrap();
        assert_eq!(
            rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(),
            [(first, 0), (first, 1)]
        );
        let (id, _) = store
            .mms_fetched("T2", "+15550001111", "", 1, 2, &[])
            .unwrap();
        store.delete(id).unwrap();
        sweep(&store, &base);
        assert!(kept.exists() && fetching.exists() && !gone.exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
