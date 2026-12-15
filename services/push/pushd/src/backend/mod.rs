//! Pluggable push server backends (Mozilla Autopush and ntfy).

pub mod autopush;
pub mod ntfy;

/// A push message received from the upstream push server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncomingPush {
    /// Backend-specific subscription ID: Autopush `channelID` or ntfy topic name.
    pub backend_id: String,
    /// Server-assigned message identifier (Autopush `version` or ntfy `id`).
    pub message_id: String,
    /// Raw opaque payload bytes (typically RFC 8291 ciphertext).
    pub payload: Vec<u8>,
}

/// Events produced by a live backend session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionEvent {
    Push(IncomingPush),
    Registered {
        channel_id: String,
        endpoint: String,
    },
    RegisterFailed {
        channel_id: String,
        status: u16,
        error: String,
    },
    Unregistered {
        channel_id: String,
    },
    Pong,
    Closed(String),
}
