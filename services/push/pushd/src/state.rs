//! Persistent registration state and bounded in-memory pending delivery queue.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::write_private_atomic;

const MAX_PENDING_PER_TOKEN: usize = 16;
const PENDING_TTL_SECS: i64 = 24 * 60 * 60;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Registration {
    pub token: String,
    pub service: String,
    pub description: String,
    #[serde(default)]
    pub vapid: Option<String>,
    /// Backend-specific identifier: Autopush `channelID` (UUIDv4) or ntfy topic name.
    pub backend_id: String,
    /// Full HTTP push endpoint URL delivered to the connector.
    pub endpoint: String,
    /// Flatpak app ID of the registering caller, if sandboxed.
    #[serde(default)]
    pub owner_app_id: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub last_message_at: i64,
    #[serde(default)]
    pub message_count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingMessage {
    pub id: String,
    pub payload: Vec<u8>,
    pub received_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub autopush_uaid: Option<String>,
    pub ntfy_last_id: Option<String>,
    pub registrations: BTreeMap<String, Registration>,
    #[serde(skip)]
    pending: BTreeMap<String, VecDeque<PendingMessage>>,
}

impl State {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str(&raw) {
            Ok(state) => state,
            Err(err) => {
                eprintln!("phonewave-pushd: ignoring corrupt state file: {err}");
                Self::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        write_private_atomic(path, &bytes)
    }

    pub fn find_by_backend_id(&self, backend_id: &str) -> Option<&Registration> {
        self.registrations
            .values()
            .find(|reg| reg.backend_id == backend_id)
    }

    pub fn record_message(&mut self, token: &str, now: i64) {
        if let Some(reg) = self.registrations.get_mut(token) {
            reg.last_message_at = now;
            reg.message_count = reg.message_count.saturating_add(1);
        }
    }

    pub fn queue_pending(&mut self, token: &str, id: String, payload: Vec<u8>, now: i64) {
        let queue = self.pending.entry(token.to_owned()).or_default();
        while queue
            .front()
            .is_some_and(|m| now.saturating_sub(m.received_at) >= PENDING_TTL_SECS)
        {
            queue.pop_front();
        }
        while queue.len() >= MAX_PENDING_PER_TOKEN {
            queue.pop_front();
        }
        queue.push_back(PendingMessage {
            id,
            payload,
            received_at: now,
        });
    }

    pub fn drain_pending(&mut self, token: &str, now: i64) -> Vec<PendingMessage> {
        let Some(queue) = self.pending.remove(token) else {
            return Vec::new();
        };
        queue
            .into_iter()
            .filter(|m| now.saturating_sub(m.received_at) < PENDING_TTL_SECS)
            .collect()
    }

    pub fn drop_pending(&mut self, token: &str) {
        self.pending.remove(token);
    }

    /// Resets backend-specific channel IDs and endpoints when switching backends.
    pub fn reset_backend_bindings(&mut self) {
        self.autopush_uaid = None;
        self.ntfy_last_id = None;
        for reg in self.registrations.values_mut() {
            reg.backend_id.clear();
            reg.endpoint.clear();
        }
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// Generates a random Autopush channel UUIDv4.
pub fn new_autopush_channel_id() -> String {
    Uuid::new_v4().to_string()
}

/// Generates a high-entropy random ntfy topic name (96 bits).
pub fn new_ntfy_topic() -> String {
    let mut bytes = [0u8; 12];
    if getrandom::fill(&mut bytes).is_err() {
        let u = Uuid::new_v4();
        bytes.copy_from_slice(&u.as_bytes()[..12]);
    }
    let mut out = String::with_capacity(3 + bytes.len() * 2);
    out.push_str("up_");
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn default_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return Some(
            PathBuf::from(xdg)
                .join("phonewave-pushd")
                .join("state.json"),
        );
    }
    let home = std::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("phonewave-pushd")
            .join("state.json"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_loads_state() {
        let dir = std::env::temp_dir().join(format!("phonewave-pushd-state-{}", Uuid::new_v4()));
        let path = dir.join("state.json");
        let mut state = State {
            autopush_uaid: Some("uaid-123".into()),
            ..State::default()
        };
        state.registrations.insert(
            "tok-1".into(),
            Registration {
                token: "tok-1".into(),
                service: "org.kde.neochat".into(),
                description: "NeoChat".into(),
                vapid: None,
                backend_id: new_autopush_channel_id(),
                endpoint: "https://updates.push.services.mozilla.com/wpush/v2/abc".into(),
                owner_app_id: None,
                created_at: 1000,
                last_message_at: 0,
                message_count: 0,
            },
        );
        state.save(&path).unwrap();
        let loaded = State::load(&path);
        assert_eq!(loaded.autopush_uaid.as_deref(), Some("uaid-123"));
        assert_eq!(loaded.registrations.len(), 1);
        assert_eq!(loaded.registrations["tok-1"].service, "org.kde.neochat");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounds_and_expires_pending_queue() {
        let mut state = State::default();
        for i in 0..20 {
            state.queue_pending("tok", format!("id-{i}"), vec![i as u8], 1000 + i);
        }
        let drained = state.drain_pending("tok", 2000);
        assert_eq!(drained.len(), MAX_PENDING_PER_TOKEN);
        assert_eq!(drained[0].id, "id-4");
        assert_eq!(drained[MAX_PENDING_PER_TOKEN - 1].id, "id-19");

        state.queue_pending("tok", "old".into(), vec![1], 1000);
        assert!(
            state
                .drain_pending("tok", 1000 + PENDING_TTL_SECS)
                .is_empty()
        );
    }

    #[test]
    fn ntfy_topic_has_expected_format() {
        let t1 = new_ntfy_topic();
        let t2 = new_ntfy_topic();
        assert!(t1.starts_with("up_"));
        assert_eq!(t1.len(), 27);
        assert_ne!(t1, t2);
    }
}
