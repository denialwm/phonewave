//! Mozilla Autopush WebSocket client (`wss://push.services.mozilla.com/`).

use std::time::Duration;

use async_io::Timer;
use async_tungstenite::tungstenite::Message;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use futures_lite::{FutureExt, StreamExt};
use serde::{Deserialize, Serialize};

use crate::backend::{IncomingPush, SessionEvent};
use crate::validation::MAX_PAYLOAD_BYTES;
use crate::ws::{PushWebSocket, connect_websocket};

const HELLO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HelloResult {
    pub uaid: String,
    pub uaid_changed: bool,
}

#[derive(Serialize)]
struct HelloRequest<'a> {
    #[serde(rename = "messageType")]
    message_type: &'static str,
    uaid: &'a str,
    use_webpush: bool,
}

#[derive(Serialize)]
struct RegisterRequest<'a> {
    #[serde(rename = "messageType")]
    message_type: &'static str,
    #[serde(rename = "channelID")]
    channel_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'a str>,
}

#[derive(Serialize)]
struct UnregisterRequest<'a> {
    #[serde(rename = "messageType")]
    message_type: &'static str,
    #[serde(rename = "channelID")]
    channel_id: &'a str,
}

#[derive(Serialize)]
struct AckRequest<'a> {
    #[serde(rename = "messageType")]
    message_type: &'static str,
    updates: [AckUpdate<'a>; 1],
}

#[derive(Serialize)]
struct AckUpdate<'a> {
    #[serde(rename = "channelID")]
    channel_id: &'a str,
    version: &'a str,
    code: u16,
}

#[derive(Deserialize)]
struct ServerFrame {
    #[serde(rename = "messageType", default)]
    message_type: String,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    uaid: Option<String>,
    #[serde(rename = "channelID", default)]
    channel_id: Option<String>,
    #[serde(rename = "pushEndpoint", default)]
    push_endpoint: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub struct AutopushSession {
    ws: PushWebSocket,
    uaid: String,
}

impl AutopushSession {
    /// Connects to an Autopush WebSocket server and performs the `hello` handshake.
    pub async fn connect(
        url: &str,
        saved_uaid: Option<&str>,
    ) -> Result<(Self, HelloResult), String> {
        let mut ws = connect_websocket(url, None).await?;
        let req = HelloRequest {
            message_type: "hello",
            uaid: saved_uaid.unwrap_or(""),
            use_webpush: true,
        };
        let payload =
            serde_json::to_string(&req).map_err(|e| format!("encode hello failed: {e}"))?;
        ws.send(Message::Text(payload.into()))
            .await
            .map_err(|e| format!("send hello failed: {e}"))?;

        let read_hello = async {
            while let Some(item) = ws.next().await {
                let msg = item.map_err(|e| format!("read hello failed: {e}"))?;
                match msg {
                    Message::Text(text) => {
                        let frame: ServerFrame = serde_json::from_str(text.as_str())
                            .map_err(|e| format!("invalid hello JSON: {e}"))?;
                        if frame.message_type != "hello" {
                            continue;
                        }
                        let status = frame.status.unwrap_or(0);
                        if status != 200 {
                            return Err(format!(
                                "Autopush hello rejected with status {status}: {}",
                                frame.error.unwrap_or_default()
                            ));
                        }
                        let uaid = frame
                            .uaid
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "Autopush hello missing uaid".to_owned())?;
                        let uaid_changed = saved_uaid.is_some_and(|prev| prev != uaid);
                        return Ok(HelloResult { uaid, uaid_changed });
                    }
                    Message::Ping(bytes) => {
                        let _ = ws.send(Message::Pong(bytes)).await;
                    }
                    Message::Close(frame) => {
                        return Err(format!("Autopush closed during hello: {frame:?}"));
                    }
                    _ => {}
                }
            }
            Err("Autopush connection closed before hello reply".to_owned())
        };
        let timeout = async {
            Timer::after(HELLO_TIMEOUT).await;
            Err("Autopush hello timed out".to_owned())
        };
        let hello = read_hello.or(timeout).await?;
        let session = Self {
            ws,
            uaid: hello.uaid.clone(),
        };
        Ok((session, hello))
    }

    pub fn uaid(&self) -> &str {
        &self.uaid
    }

    pub async fn send_register(
        &mut self,
        channel_id: &str,
        vapid: Option<&str>,
    ) -> Result<(), String> {
        let req = RegisterRequest {
            message_type: "register",
            channel_id,
            key: vapid,
        };
        let payload =
            serde_json::to_string(&req).map_err(|e| format!("encode register failed: {e}"))?;
        self.ws
            .send(Message::Text(payload.into()))
            .await
            .map_err(|e| format!("send register failed: {e}"))
    }

    pub async fn send_unregister(&mut self, channel_id: &str) -> Result<(), String> {
        let req = UnregisterRequest {
            message_type: "unregister",
            channel_id,
        };
        let payload =
            serde_json::to_string(&req).map_err(|e| format!("encode unregister failed: {e}"))?;
        self.ws
            .send(Message::Text(payload.into()))
            .await
            .map_err(|e| format!("send unregister failed: {e}"))
    }

    pub async fn send_ack(&mut self, channel_id: &str, version: &str) -> Result<(), String> {
        let req = AckRequest {
            message_type: "ack",
            updates: [AckUpdate {
                channel_id,
                version,
                code: 100,
            }],
        };
        let payload = serde_json::to_string(&req).map_err(|e| format!("encode ack failed: {e}"))?;
        self.ws
            .send(Message::Text(payload.into()))
            .await
            .map_err(|e| format!("send ack failed: {e}"))
    }

    pub async fn send_ping(&mut self) -> Result<(), String> {
        // Autopush responds to both RFC 6455 Ping and JSON `{}` ping.
        self.ws
            .send(Message::Text("{}".into()))
            .await
            .map_err(|e| format!("send ping failed: {e}"))
    }

    pub async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }

    pub async fn next_event(&mut self) -> SessionEvent {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    if let Some(event) = parse_server_text(text.as_str()) {
                        return event;
                    }
                }
                Some(Ok(Message::Ping(bytes))) => {
                    if let Err(err) = self.ws.send(Message::Pong(bytes)).await {
                        return SessionEvent::Closed(format!("pong failed: {err}"));
                    }
                }
                Some(Ok(Message::Pong(_))) => return SessionEvent::Pong,
                Some(Ok(Message::Close(frame))) => {
                    return SessionEvent::Closed(format!("server closed connection: {frame:?}"));
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => return SessionEvent::Closed(format!("WebSocket error: {err}")),
                None => return SessionEvent::Closed("WebSocket EOF".into()),
            }
        }
    }
}

pub fn decode_autopush_data(data: Option<&str>) -> Result<Vec<u8>, String> {
    let Some(raw) = data else {
        return Ok(Vec::new());
    };
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw)
        .or_else(|_| URL_SAFE.decode(raw))
        .or_else(|_| STANDARD.decode(raw))
        .map_err(|e| format!("invalid base64url notification data: {e}"))?;
    if decoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "push payload exceeds limit ({} > {MAX_PAYLOAD_BYTES})",
            decoded.len()
        ));
    }
    Ok(decoded)
}

fn parse_server_text(text: &str) -> Option<SessionEvent> {
    let trimmed = text.trim();
    if trimmed == "{}" {
        return Some(SessionEvent::Pong);
    }
    let frame: ServerFrame = match serde_json::from_str(trimmed) {
        Ok(frame) => frame,
        Err(err) => {
            eprintln!("phonewave-pushd: ignoring malformed Autopush JSON: {err}");
            return None;
        }
    };
    match frame.message_type.as_str() {
        "register" => {
            let channel_id = frame.channel_id?;
            let status = frame.status.unwrap_or(500);
            if status == 200
                && let Some(endpoint) = frame.push_endpoint
                && !endpoint.is_empty()
            {
                return Some(SessionEvent::Registered {
                    channel_id,
                    endpoint,
                });
            }
            Some(SessionEvent::RegisterFailed {
                channel_id,
                status,
                error: frame.error.unwrap_or_else(|| format!("status {status}")),
            })
        }
        "unregister" => {
            let channel_id = frame.channel_id?;
            Some(SessionEvent::Unregistered { channel_id })
        }
        "notification" => {
            let channel_id = frame.channel_id?;
            let version = frame.version.unwrap_or_default();
            match decode_autopush_data(frame.data.as_deref()) {
                Ok(payload) => Some(SessionEvent::Push(IncomingPush {
                    backend_id: channel_id,
                    message_id: version,
                    payload,
                })),
                Err(err) => {
                    eprintln!("phonewave-pushd: dropping malformed Autopush payload: {err}");
                    None
                }
            }
        }
        "ping" | "" => Some(SessionEvent::Pong),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_autopush_frames() {
        let reg = r#"{"messageType":"register","status":200,"channelID":"ch-1","pushEndpoint":"https://updates.push.services.mozilla.com/wpush/v2/xyz"}"#;
        assert_eq!(
            parse_server_text(reg),
            Some(SessionEvent::Registered {
                channel_id: "ch-1".into(),
                endpoint: "https://updates.push.services.mozilla.com/wpush/v2/xyz".into(),
            })
        );

        let data = URL_SAFE_NO_PAD.encode(b"\x00\x01hello");
        let notif = format!(
            r#"{{"messageType":"notification","channelID":"ch-1","version":"v42","data":"{data}","headers":{{"encoding":"aes128gcm"}}}}"#
        );
        assert_eq!(
            parse_server_text(&notif),
            Some(SessionEvent::Push(IncomingPush {
                backend_id: "ch-1".into(),
                message_id: "v42".into(),
                payload: b"\x00\x01hello".to_vec(),
            }))
        );

        let empty_notif = r#"{"messageType":"notification","channelID":"ch-1","version":"v43"}"#;
        assert_eq!(
            parse_server_text(empty_notif),
            Some(SessionEvent::Push(IncomingPush {
                backend_id: "ch-1".into(),
                message_id: "v43".into(),
                payload: Vec::new(),
            }))
        );

        assert_eq!(parse_server_text("{}"), Some(SessionEvent::Pong));
    }
}
