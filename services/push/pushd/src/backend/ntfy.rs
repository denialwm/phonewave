//! ntfy UnifiedPush WebSocket client (`https://ntfy.sh` or self-hosted).

use std::time::Duration;

use async_io::Timer;
use async_tungstenite::tungstenite::Message;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use futures_lite::{FutureExt, StreamExt};
use serde::Deserialize;
use url::Url;

use crate::backend::{IncomingPush, SessionEvent};
use crate::validation::MAX_PAYLOAD_BYTES;
use crate::ws::{PushWebSocket, connect_websocket};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct NtfyEvent {
    #[serde(default)]
    id: String,
    #[serde(default)]
    event: String,
    #[serde(default)]
    topic: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    encoding: Option<String>,
}

/// Builds the UnifiedPush endpoint URL handed to apps for an ntfy topic.
pub fn endpoint_url(base_url: &str, topic: &str) -> String {
    let base = base_url.trim_end_matches('/');
    format!("{base}/{topic}?up=1")
}

/// Builds the multiplexed WebSocket subscription URL for one or more topics.
pub fn subscribe_ws_url(
    base_url: &str,
    topics: &[String],
    since: Option<&str>,
) -> Result<String, String> {
    if topics.is_empty() {
        return Err("no ntfy topics to subscribe to".into());
    }
    let mut url = Url::parse(base_url).map_err(|e| format!("invalid ntfy URL: {e}"))?;
    let ws_scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("unsupported ntfy scheme: {other}")),
    };
    url.set_scheme(ws_scheme)
        .map_err(|_| "failed to switch ntfy URL to WebSocket scheme".to_owned())?;

    let joined_topics = topics.join(",");
    let base_path = url.path().trim_end_matches('/');
    let full_path = if base_path.is_empty() {
        format!("/{joined_topics}/ws")
    } else {
        format!("{base_path}/{joined_topics}/ws")
    };
    url.set_path(&full_path);
    if let Some(since_id) = since
        && !since_id.is_empty()
    {
        url.query_pairs_mut().append_pair("since", since_id);
    }
    Ok(url.to_string())
}

/// Formats an optional ntfy auth token or `user:password` credential into an `Authorization` header.
pub fn authorization_header(token: Option<&str>) -> Option<String> {
    let raw = token?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("Bearer ") || raw.starts_with("Basic ") {
        return Some(raw.to_owned());
    }
    if raw.contains(':') {
        return Some(format!("Basic {}", STANDARD.encode(raw.as_bytes())));
    }
    Some(format!("Bearer {raw}"))
}

pub struct NtfySession {
    ws: PushWebSocket,
    topics: Vec<String>,
}

impl NtfySession {
    pub async fn connect(
        base_url: &str,
        mut topics: Vec<String>,
        auth_token: Option<&str>,
        since: Option<&str>,
    ) -> Result<Self, String> {
        topics.sort();
        topics.dedup();
        let ws_url = subscribe_ws_url(base_url, &topics, since)?;
        let auth = authorization_header(auth_token);
        let mut ws = connect_websocket(&ws_url, auth.as_deref()).await?;

        let wait_open = async {
            while let Some(item) = ws.next().await {
                let msg = item.map_err(|e| format!("ntfy read failed during open: {e}"))?;
                match msg {
                    Message::Text(text) => {
                        let parsed: NtfyEvent = serde_json::from_str(text.as_str())
                            .map_err(|e| format!("invalid ntfy JSON during open: {e}"))?;
                        if parsed.event == "open" {
                            return Ok(());
                        }
                    }
                    Message::Ping(bytes) => {
                        let _ = ws.send(Message::Pong(bytes)).await;
                    }
                    Message::Close(frame) => {
                        return Err(format!("ntfy closed before open: {frame:?}"));
                    }
                    _ => {}
                }
            }
            Err("ntfy stream closed before open event".to_owned())
        };
        let timeout = async {
            Timer::after(OPEN_TIMEOUT).await;
            Err("ntfy open event timed out".to_owned())
        };
        wait_open.or(timeout).await?;

        Ok(Self { ws, topics })
    }

    pub fn topics(&self) -> &[String] {
        &self.topics
    }

    pub async fn send_ping(&mut self) -> Result<(), String> {
        self.ws
            .send(Message::Ping(Vec::new().into()))
            .await
            .map_err(|e| format!("ntfy ping failed: {e}"))
    }

    pub async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }

    pub async fn next_event(&mut self) -> SessionEvent {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    if let Some(event) = parse_ntfy_text(text.as_str()) {
                        return event;
                    }
                }
                Some(Ok(Message::Ping(bytes))) => {
                    if let Err(err) = self.ws.send(Message::Pong(bytes)).await {
                        return SessionEvent::Closed(format!("ntfy pong failed: {err}"));
                    }
                }
                Some(Ok(Message::Pong(_))) => return SessionEvent::Pong,
                Some(Ok(Message::Close(frame))) => {
                    return SessionEvent::Closed(format!("ntfy closed connection: {frame:?}"));
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => {
                    return SessionEvent::Closed(format!("ntfy WebSocket error: {err}"));
                }
                None => return SessionEvent::Closed("ntfy WebSocket EOF".into()),
            }
        }
    }
}

fn decode_ntfy_payload(message: &str, encoding: Option<&str>) -> Result<Vec<u8>, String> {
    let bytes = if encoding
        .map(|e| e.eq_ignore_ascii_case("base64"))
        .unwrap_or(false)
    {
        STANDARD
            .decode(message)
            .or_else(|_| STANDARD_NO_PAD.decode(message))
            .or_else(|_| URL_SAFE.decode(message))
            .or_else(|_| URL_SAFE_NO_PAD.decode(message))
            .map_err(|e| format!("invalid base64 ntfy payload: {e}"))?
    } else {
        message.as_bytes().to_vec()
    };
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "ntfy payload exceeds limit ({} > {MAX_PAYLOAD_BYTES})",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn parse_ntfy_text(text: &str) -> Option<SessionEvent> {
    let event: NtfyEvent = match serde_json::from_str(text) {
        Ok(event) => event,
        Err(err) => {
            eprintln!("phonewave-pushd: ignoring malformed ntfy JSON: {err}");
            return None;
        }
    };
    match event.event.as_str() {
        "message" => match decode_ntfy_payload(&event.message, event.encoding.as_deref()) {
            Ok(payload) => Some(SessionEvent::Push(IncomingPush {
                backend_id: event.topic,
                message_id: event.id,
                payload,
            })),
            Err(err) => {
                eprintln!("phonewave-pushd: dropping malformed ntfy payload: {err}");
                None
            }
        },
        "keepalive" => Some(SessionEvent::Pong),
        "open" => None,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_endpoints_and_ws_urls() {
        assert_eq!(
            endpoint_url("https://ntfy.sh/", "up_abc"),
            "https://ntfy.sh/up_abc?up=1"
        );
        assert_eq!(
            subscribe_ws_url(
                "https://push.example.org/ntfy",
                &["up_a".into(), "up_b".into()],
                Some("msg123")
            )
            .unwrap(),
            "wss://push.example.org/ntfy/up_a,up_b/ws?since=msg123"
        );
        assert_eq!(
            subscribe_ws_url("http://127.0.0.1:8080", &["up_a".into()], None).unwrap(),
            "ws://127.0.0.1:8080/up_a/ws"
        );
    }

    #[test]
    fn formats_authorization_headers() {
        assert_eq!(authorization_header(None), None);
        assert_eq!(authorization_header(Some("  ")), None);
        assert_eq!(
            authorization_header(Some("tk_abc")),
            Some("Bearer tk_abc".into())
        );
        assert_eq!(
            authorization_header(Some("alice:secret")),
            Some(format!("Basic {}", STANDARD.encode(b"alice:secret")))
        );
        assert_eq!(
            authorization_header(Some("Bearer already")),
            Some("Bearer already".into())
        );
    }

    #[test]
    fn parses_text_and_base64_ntfy_messages() {
        let plain =
            r#"{"id":"m1","time":1700000000,"event":"message","topic":"up_1","message":"wake"}"#;
        assert_eq!(
            parse_ntfy_text(plain),
            Some(SessionEvent::Push(IncomingPush {
                backend_id: "up_1".into(),
                message_id: "m1".into(),
                payload: b"wake".to_vec(),
            }))
        );

        let b64 = STANDARD.encode(b"\xff\x00\xabencrypted");
        let bin = format!(
            r#"{{"id":"m2","time":1700000001,"event":"message","topic":"up_1","message":"{b64}","encoding":"base64"}}"#
        );
        assert_eq!(
            parse_ntfy_text(&bin),
            Some(SessionEvent::Push(IncomingPush {
                backend_id: "up_1".into(),
                message_id: "m2".into(),
                payload: b"\xff\x00\xabencrypted".to_vec(),
            }))
        );

        let ka = r#"{"id":"k1","time":1700000002,"event":"keepalive","topic":"up_1"}"#;
        assert_eq!(parse_ntfy_text(ka), Some(SessionEvent::Pong));
    }
}
