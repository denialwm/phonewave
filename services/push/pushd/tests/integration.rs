//! End-to-end integration tests for `phonewave-pushd` against local mock Autopush and ntfy servers.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use async_io::{Async, Timer};
use async_tungstenite::accept_hdr_async;
use async_tungstenite::tungstenite::Message;
use async_tungstenite::tungstenite::handshake::server::{Request, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_lite::{FutureExt, StreamExt};
use serde_json::{Value, json};
use uuid::Uuid;

use phonewave_pushd::config::{BackendKind, Config};
use phonewave_pushd::connector::{BoxFuture, ConnectorSink, DeliveryOutcome};
use phonewave_pushd::daemon::Daemon;
use phonewave_pushd::dbus_api::{CallerInfo, Command, ConfigPatch, RegisterReply};
use phonewave_pushd::lifecycle::LifecycleEvent;
use phonewave_pushd::state::{Registration, State};

#[derive(Clone, Debug, Eq, PartialEq)]
enum SinkEvent {
    NewEndpoint {
        service: String,
        token: String,
        endpoint: String,
    },
    Message {
        service: String,
        token: String,
        payload: Vec<u8>,
        id: String,
    },
    Unregistered {
        service: String,
        token: String,
    },
}

#[derive(Clone)]
struct MockSink {
    tx: Sender<SinkEvent>,
    outcome: Arc<Mutex<DeliveryOutcome>>,
}

impl MockSink {
    fn new() -> (Self, Receiver<SinkEvent>) {
        let (tx, rx) = async_channel::unbounded();
        (
            Self {
                tx,
                outcome: Arc::new(Mutex::new(DeliveryOutcome::Delivered)),
            },
            rx,
        )
    }

    fn set_outcome(&self, next: DeliveryOutcome) {
        *self.outcome.lock().unwrap() = next;
    }
}

impl ConnectorSink for MockSink {
    fn new_endpoint<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        endpoint: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        let ev = SinkEvent::NewEndpoint {
            service: service.to_owned(),
            token: token.to_owned(),
            endpoint: endpoint.to_owned(),
        };
        Box::pin(async move {
            let _ = self.tx.send(ev).await;
            DeliveryOutcome::Delivered
        })
    }

    fn message<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        payload: &'a [u8],
        id: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        let ev = SinkEvent::Message {
            service: service.to_owned(),
            token: token.to_owned(),
            payload: payload.to_vec(),
            id: id.to_owned(),
        };
        let outcome = self.outcome.lock().unwrap().clone();
        Box::pin(async move {
            if outcome == DeliveryOutcome::Delivered {
                let _ = self.tx.send(ev).await;
            }
            outcome
        })
    }

    fn unregistered<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        let ev = SinkEvent::Unregistered {
            service: service.to_owned(),
            token: token.to_owned(),
        };
        Box::pin(async move {
            let _ = self.tx.send(ev).await;
            DeliveryOutcome::Delivered
        })
    }
}

async fn recv_timeout<T>(rx: &Receiver<T>, secs: u64) -> T {
    rx.recv()
        .or(async {
            Timer::after(Duration::from_secs(secs)).await;
            panic!("timed out waiting for event");
        })
        .await
        .expect("channel closed")
}

fn test_vapid_key() -> String {
    let mut raw = [0u8; 65];
    raw[0] = 0x04;
    for (i, byte) in raw[1..].iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(11).wrapping_add(3);
    }
    URL_SAFE_NO_PAD.encode(raw)
}

fn caller(sender: &str) -> CallerInfo {
    CallerInfo {
        sender: sender.to_owned(),
        flatpak_app_id: None,
    }
}

struct MockAutopushHandle {
    url: String,
    incoming: Receiver<Value>,
    outgoing: Sender<Value>,
}

fn spawn_mock_autopush(assigned_uaid: &str) -> MockAutopushHandle {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (in_tx, in_rx) = async_channel::unbounded::<Value>();
    let (out_tx, out_rx) = async_channel::unbounded::<Value>();
    let assigned_uaid = assigned_uaid.to_owned();

    std::thread::spawn(move || {
        async_io::block_on(async move {
            let listener = Async::new(listener).unwrap();
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut ws) = async_tungstenite::accept_async(stream).await else {
                    continue;
                };
                loop {
                    enum Action {
                        FromClient(Option<Result<Message, async_tungstenite::tungstenite::Error>>),
                        PushOut(Option<Value>),
                    }
                    let act = async { Action::FromClient(ws.next().await) }
                        .or(async { Action::PushOut(out_rx.recv().await.ok()) })
                        .await;
                    match act {
                        Action::FromClient(Some(Ok(Message::Text(text)))) => {
                            let val: Value =
                                serde_json::from_str(text.as_str()).unwrap_or(json!({}));
                            let _ = in_tx.send(val.clone()).await;
                            let kind = val.get("messageType").and_then(Value::as_str).unwrap_or("");
                            let reply = match kind {
                                "hello" => Some(json!({
                                    "messageType": "hello",
                                    "status": 200,
                                    "uaid": assigned_uaid,
                                    "use_webpush": true
                                })),
                                "register" => {
                                    let ch = val["channelID"].as_str().unwrap_or("");
                                    Some(json!({
                                        "messageType": "register",
                                        "status": 200,
                                        "channelID": ch,
                                        "pushEndpoint": format!("https://mock-autopush.test/wpush/v2/{ch}")
                                    }))
                                }
                                "unregister" => {
                                    let ch = val["channelID"].as_str().unwrap_or("");
                                    Some(json!({
                                        "messageType": "unregister",
                                        "status": 200,
                                        "channelID": ch
                                    }))
                                }
                                "" if text.trim() == "{}" => Some(json!({})),
                                _ => None,
                            };
                            if let Some(reply) = reply {
                                let _ = ws.send(Message::Text(reply.to_string().into())).await;
                            }
                        }
                        Action::FromClient(Some(Ok(Message::Close(_))) | None | Some(Err(_))) => {
                            break;
                        }
                        Action::FromClient(_) => {}
                        Action::PushOut(Some(val)) => {
                            if ws
                                .send(Message::Text(val.to_string().into()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Action::PushOut(None) => return,
                    }
                }
            }
        });
    });

    MockAutopushHandle {
        url: format!("ws://{addr}/"),
        incoming: in_rx,
        outgoing: out_tx,
    }
}

struct MockNtfyHandle {
    base_url: String,
    connections: Receiver<(String, Option<String>)>,
    outgoing: Sender<Value>,
}

fn spawn_mock_ntfy() -> MockNtfyHandle {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (conn_tx, conn_rx) = async_channel::unbounded::<(String, Option<String>)>();
    let (out_tx, out_rx) = async_channel::unbounded::<Value>();

    std::thread::spawn(move || {
        async_io::block_on(async move {
            let listener = Async::new(listener).unwrap();
            while let Ok((stream, _)) = listener.accept().await {
                let mut uri = String::new();
                let mut auth = None;
                let cb = |req: &Request, resp: Response| {
                    uri = req.uri().to_string();
                    auth = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Ok(resp)
                };
                let Ok(mut ws) = accept_hdr_async(stream, cb).await else {
                    continue;
                };
                let _ = conn_tx.send((uri, auth)).await;
                let open = json!({
                    "id": "open-1",
                    "time": 1700000000,
                    "event": "open",
                    "topic": "all"
                });
                if ws
                    .send(Message::Text(open.to_string().into()))
                    .await
                    .is_err()
                {
                    continue;
                }
                loop {
                    enum Action {
                        FromClient(Option<Result<Message, async_tungstenite::tungstenite::Error>>),
                        PushOut(Option<Value>),
                    }
                    let act = async { Action::FromClient(ws.next().await) }
                        .or(async { Action::PushOut(out_rx.recv().await.ok()) })
                        .await;
                    match act {
                        Action::FromClient(Some(Ok(Message::Ping(b)))) => {
                            let _ = ws.send(Message::Pong(b)).await;
                        }
                        Action::FromClient(Some(Ok(Message::Close(_))) | None | Some(Err(_))) => {
                            break;
                        }
                        Action::FromClient(_) => {}
                        Action::PushOut(Some(val)) => {
                            if ws
                                .send(Message::Text(val.to_string().into()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Action::PushOut(None) => return,
                    }
                }
            }
        });
    });

    MockNtfyHandle {
        base_url: format!("http://{addr}"),
        connections: conn_rx,
        outgoing: out_tx,
    }
}

#[test]
fn autopush_register_deliver_ack_resume_and_unregister() {
    let server = spawn_mock_autopush("uaid-test-1");
    let (sink, sink_rx) = MockSink::new();
    let (cmd_tx, cmd_rx) = async_channel::bounded(32);
    let (life_tx, life_rx) = async_channel::bounded(16);

    let cfg = Config {
        enabled: true,
        backend: BackendKind::Autopush,
        autopush_url: server.url.clone(),
        ..Config::default()
    };

    let daemon_thread = std::thread::spawn(move || {
        async_io::block_on(async move {
            let daemon = Daemon::new(cfg, None, State::default(), None, sink, None, None);
            daemon.run(cmd_rx, life_rx).await;
        });
    });

    async_io::block_on(async move {
        let vapid = test_vapid_key();
        let (rep_tx, rep_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Register {
                service: "org.kde.neochat".into(),
                token: "tok-neochat".into(),
                description: "NeoChat".into(),
                vapid: Some(vapid.clone()),
                caller: caller(":1.10"),
                reply: rep_tx,
            })
            .await
            .unwrap();

        let hello = recv_timeout(&server.incoming, 5).await;
        assert_eq!(hello["messageType"], "hello");
        assert_eq!(hello["use_webpush"], true);

        let reg_frame = recv_timeout(&server.incoming, 5).await;
        assert_eq!(reg_frame["messageType"], "register");
        assert_eq!(reg_frame["key"], vapid);
        let channel_id = reg_frame["channelID"].as_str().unwrap().to_owned();

        assert_eq!(recv_timeout(&rep_rx, 5).await, RegisterReply::Succeeded);
        let endpoint_ev = recv_timeout(&sink_rx, 5).await;
        assert_eq!(
            endpoint_ev,
            SinkEvent::NewEndpoint {
                service: "org.kde.neochat".into(),
                token: "tok-neochat".into(),
                endpoint: format!("https://mock-autopush.test/wpush/v2/{channel_id}"),
            }
        );

        // Unauthorized caller attempting to hijack the same token under a different service fails.
        let (bad_tx, bad_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Register {
                service: "org.evil.App".into(),
                token: "tok-neochat".into(),
                description: String::new(),
                vapid: None,
                caller: caller(":1.99"),
                reply: bad_tx,
            })
            .await
            .unwrap();
        assert_eq!(
            recv_timeout(&bad_rx, 5).await,
            RegisterReply::Failed("UNAUTHORIZED")
        );

        // Server delivers an RFC 8291 encrypted push payload; daemon delivers and sends ack.
        let cipher = b"\x01\x02\x03\x04encrypted-aes128gcm";
        server
            .outgoing
            .send(json!({
                "messageType": "notification",
                "channelID": channel_id,
                "version": "ver-1",
                "data": URL_SAFE_NO_PAD.encode(cipher),
                "headers": { "encoding": "aes128gcm" }
            }))
            .await
            .unwrap();

        let msg_ev = recv_timeout(&sink_rx, 5).await;
        assert_eq!(
            msg_ev,
            SinkEvent::Message {
                service: "org.kde.neochat".into(),
                token: "tok-neochat".into(),
                payload: cipher.to_vec(),
                id: "ver-1".into(),
            }
        );

        let ack = recv_timeout(&server.incoming, 5).await;
        assert_eq!(ack["messageType"], "ack");
        assert_eq!(ack["updates"][0]["channelID"], channel_id);
        assert_eq!(ack["updates"][0]["version"], "ver-1");
        assert_eq!(ack["updates"][0]["code"], 100);

        // Resume from s2idle triggers an immediate keepalive ping frame (`{}`).
        life_tx.send(LifecycleEvent::Resumed).await.unwrap();
        let ping = recv_timeout(&server.incoming, 5).await;
        assert_eq!(ping, json!({}));

        // Unregister notifies Autopush and the connector.
        let (un_tx, un_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Unregister {
                token: "tok-neochat".into(),
                caller: caller(":1.10"),
                reply: un_tx,
            })
            .await
            .unwrap();
        recv_timeout(&un_rx, 5).await;
        let unreg_frame = recv_timeout(&server.incoming, 5).await;
        assert_eq!(unreg_frame["messageType"], "unregister");
        assert_eq!(unreg_frame["channelID"], channel_id);
        assert_eq!(
            recv_timeout(&sink_rx, 5).await,
            SinkEvent::Unregistered {
                service: "org.kde.neochat".into(),
                token: "tok-neochat".into(),
            }
        );

        drop(cmd_tx);
    });

    daemon_thread.join().unwrap();
}

#[test]
fn autopush_recovers_from_uaid_reset_and_flushes_pending_queue() {
    let server = spawn_mock_autopush("uaid-brand-new");
    let (sink, sink_rx) = MockSink::new();
    let sink_ctl = sink.clone();
    let (cmd_tx, cmd_rx) = async_channel::bounded(32);
    let (_life_tx, life_rx) = async_channel::bounded(16);

    let mut initial_state = State::default();
    initial_state.autopush_uaid = Some("uaid-expired".into());
    let ch_id = Uuid::new_v4().to_string();
    initial_state.registrations.insert(
        "tok-tuba".into(),
        Registration {
            token: "tok-tuba".into(),
            service: "dev.geopjr.Tuba".into(),
            description: "Tuba".into(),
            vapid: None,
            backend_id: ch_id.clone(),
            endpoint: "https://old-endpoint.test/stale".into(),
            owner_app_id: None,
            created_at: 100,
            last_message_at: 0,
            message_count: 0,
        },
    );

    let cfg = Config {
        enabled: true,
        backend: BackendKind::Autopush,
        autopush_url: server.url.clone(),
        ..Config::default()
    };

    let daemon_thread = std::thread::spawn(move || {
        async_io::block_on(async move {
            let daemon = Daemon::new(cfg, None, initial_state, None, sink, None, None);
            daemon.run(cmd_rx, life_rx).await;
        });
    });

    async_io::block_on(async move {
        let hello = recv_timeout(&server.incoming, 5).await;
        assert_eq!(hello["uaid"], "uaid-expired");

        // Server returned a different uaid, so daemon must re-register existing channel automatically.
        let rereg = recv_timeout(&server.incoming, 5).await;
        assert_eq!(rereg["messageType"], "register");
        assert_eq!(rereg["channelID"], ch_id);

        assert_eq!(
            recv_timeout(&sink_rx, 5).await,
            SinkEvent::NewEndpoint {
                service: "dev.geopjr.Tuba".into(),
                token: "tok-tuba".into(),
                endpoint: format!("https://mock-autopush.test/wpush/v2/{ch_id}"),
            }
        );

        // Simulate closed non-activatable app: push is queued and acked, then delivered on re-register.
        sink_ctl.set_outcome(DeliveryOutcome::ServiceUnavailable);
        server
            .outgoing
            .send(json!({
                "messageType": "notification",
                "channelID": ch_id,
                "version": "ver-missed",
                "data": URL_SAFE_NO_PAD.encode(b"missed-payload")
            }))
            .await
            .unwrap();
        let ack = recv_timeout(&server.incoming, 5).await;
        assert_eq!(ack["messageType"], "ack");
        assert_eq!(ack["updates"][0]["version"], "ver-missed");

        // App starts back up and re-registers its token.
        sink_ctl.set_outcome(DeliveryOutcome::Delivered);
        let (rep_tx, rep_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Register {
                service: "dev.geopjr.Tuba".into(),
                token: "tok-tuba".into(),
                description: "Tuba".into(),
                vapid: None,
                caller: caller(":1.20"),
                reply: rep_tx,
            })
            .await
            .unwrap();
        assert_eq!(recv_timeout(&rep_rx, 5).await, RegisterReply::Succeeded);
        let _ = recv_timeout(&sink_rx, 5).await; // NewEndpoint
        assert_eq!(
            recv_timeout(&sink_rx, 5).await,
            SinkEvent::Message {
                service: "dev.geopjr.Tuba".into(),
                token: "tok-tuba".into(),
                payload: b"missed-payload".to_vec(),
                id: "ver-missed".into(),
            }
        );

        drop(cmd_tx);
    });

    daemon_thread.join().unwrap();
}

#[test]
fn ntfy_multiplex_auth_and_live_backend_switch() {
    let ntfy = spawn_mock_ntfy();
    let autopush = spawn_mock_autopush("uaid-migrated");
    let (sink, sink_rx) = MockSink::new();
    let (cmd_tx, cmd_rx) = async_channel::bounded(32);
    let (_life_tx, life_rx) = async_channel::bounded(16);

    let cfg = Config {
        enabled: true,
        backend: BackendKind::Ntfy,
        autopush_url: autopush.url.clone(),
        ntfy_url: ntfy.base_url.clone(),
        ntfy_auth_token: Some("tk_phonewave".into()),
    };

    let daemon_thread = std::thread::spawn(move || {
        async_io::block_on(async move {
            let daemon = Daemon::new(cfg, None, State::default(), None, sink, None, None);
            daemon.run(cmd_rx, life_rx).await;
        });
    });

    async_io::block_on(async move {
        let (rep_tx, rep_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Register {
                service: "org.kde.tokodon".into(),
                token: "tok-tokodon".into(),
                description: "Tokodon".into(),
                vapid: None,
                caller: caller(":1.30"),
                reply: rep_tx,
            })
            .await
            .unwrap();
        assert_eq!(recv_timeout(&rep_rx, 5).await, RegisterReply::Succeeded);

        let SinkEvent::NewEndpoint { endpoint, .. } = recv_timeout(&sink_rx, 5).await else {
            panic!("expected NewEndpoint");
        };
        assert!(endpoint.starts_with(&ntfy.base_url));
        assert!(endpoint.ends_with("?up=1"));
        let topic = endpoint
            .trim_start_matches(&ntfy.base_url)
            .trim_start_matches('/')
            .trim_end_matches("?up=1")
            .to_owned();

        let (uri, auth) = recv_timeout(&ntfy.connections, 5).await;
        assert_eq!(uri, format!("/{topic}/ws"));
        assert_eq!(auth.as_deref(), Some("Bearer tk_phonewave"));

        // Deliver a base64 binary payload over ntfy.
        let payload = b"\xde\xad\xbe\xefwebpush";
        ntfy.outgoing
            .send(json!({
                "id": "ntfy-msg-1",
                "time": 1700000100,
                "event": "message",
                "topic": topic,
                "message": STANDARD.encode(payload),
                "encoding": "base64"
            }))
            .await
            .unwrap();

        assert_eq!(
            recv_timeout(&sink_rx, 5).await,
            SinkEvent::Message {
                service: "org.kde.tokodon".into(),
                token: "tok-tokodon".into(),
                payload: payload.to_vec(),
                id: "ntfy-msg-1".into(),
            }
        );

        // Live switch from ntfy -> Autopush migrates existing registrations and pushes NewEndpoint.
        let (cfg_tx, cfg_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Configure {
                patch: ConfigPatch {
                    backend: Some(BackendKind::Autopush),
                    ..ConfigPatch::default()
                },
                reply: cfg_tx,
            })
            .await
            .unwrap();
        assert!(recv_timeout(&cfg_rx, 5).await.is_ok());

        let hello = recv_timeout(&autopush.incoming, 5).await;
        assert_eq!(hello["messageType"], "hello");
        let reg = recv_timeout(&autopush.incoming, 5).await;
        assert_eq!(reg["messageType"], "register");
        let migrated_ch = reg["channelID"].as_str().unwrap().to_owned();

        assert_eq!(
            recv_timeout(&sink_rx, 5).await,
            SinkEvent::NewEndpoint {
                service: "org.kde.tokodon".into(),
                token: "tok-tokodon".into(),
                endpoint: format!("https://mock-autopush.test/wpush/v2/{migrated_ch}"),
            }
        );

        // Disabling refuses new registrations with ACTION_REQUIRED.
        let (dis_tx, dis_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Configure {
                patch: ConfigPatch {
                    enabled: Some(false),
                    ..ConfigPatch::default()
                },
                reply: dis_tx,
            })
            .await
            .unwrap();
        assert!(recv_timeout(&dis_rx, 5).await.is_ok());

        let (ref_tx, ref_rx) = async_channel::bounded(1);
        cmd_tx
            .send(Command::Register {
                service: "org.example.NewApp".into(),
                token: "tok-new".into(),
                description: String::new(),
                vapid: None,
                caller: caller(":1.40"),
                reply: ref_tx,
            })
            .await
            .unwrap();
        assert_eq!(
            recv_timeout(&ref_rx, 5).await,
            RegisterReply::Failed("ACTION_REQUIRED")
        );

        drop(cmd_tx);
    });

    daemon_thread.join().unwrap();
}

struct TestConnector {
    events: Sender<SinkEvent>,
}

#[zbus::interface(name = "org.unifiedpush.Connector2")]
impl TestConnector {
    async fn new_endpoint(
        &self,
        args: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    ) -> std::collections::HashMap<String, zbus::zvariant::OwnedValue> {
        let token = args
            .get("token")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let endpoint = args
            .get("endpoint")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let _ = self
            .events
            .send(SinkEvent::NewEndpoint {
                service: "org.example.DbusApp".into(),
                token,
                endpoint,
            })
            .await;
        std::collections::HashMap::new()
    }

    async fn message(
        &self,
        args: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    ) -> std::collections::HashMap<String, zbus::zvariant::OwnedValue> {
        let token = args
            .get("token")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let payload = args
            .get("message")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| Vec::<u8>::try_from(v).ok())
            .unwrap_or_default();
        let id = args
            .get("id")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let _ = self
            .events
            .send(SinkEvent::Message {
                service: "org.example.DbusApp".into(),
                token,
                payload,
                id,
            })
            .await;
        std::collections::HashMap::new()
    }

    async fn unregistered(
        &self,
        args: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    ) -> std::collections::HashMap<String, zbus::zvariant::OwnedValue> {
        let token = args
            .get("token")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let _ = self
            .events
            .send(SinkEvent::Unregistered {
                service: "org.example.DbusApp".into(),
                token,
            })
            .await;
        std::collections::HashMap::new()
    }
}

#[test]
fn real_private_dbus_roundtrip_distributor2_connector2_and_push1() {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::process::{Command as ProcCommand, Stdio};
    use zbus::connection::Builder;
    use zbus::zvariant::{OwnedValue, Value as ZValue};

    let Ok(mut bus_proc) = ProcCommand::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let mut stdout = BufReader::new(bus_proc.stdout.take().unwrap());
    let mut bus_addr = String::new();
    stdout.read_line(&mut bus_addr).unwrap();
    let bus_addr = bus_addr.trim().to_owned();
    assert!(!bus_addr.is_empty());

    let server = spawn_mock_autopush("uaid-dbus-test");
    let cfg = Config {
        enabled: true,
        backend: BackendKind::Autopush,
        autopush_url: server.url.clone(),
        ..Config::default()
    };

    let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
    let bus_addr_daemon = bus_addr.clone();
    let daemon_thread = std::thread::spawn(move || {
        async_io::block_on(async move {
            let (cmd_tx, cmd_rx) = async_channel::bounded(32);
            let (_life_tx, life_rx) = async_channel::bounded(8);
            let snapshot = Arc::new(Mutex::new(
                phonewave_pushd::dbus_api::ManagementSnapshot::from_config(&cfg),
            ));
            let dist = phonewave_pushd::dbus_api::DistributorInterface::new(cmd_tx.clone());
            let mgmt =
                phonewave_pushd::dbus_api::ManagementInterface::new(Arc::clone(&snapshot), cmd_tx);
            let conn = Builder::address(bus_addr_daemon.as_str())
                .unwrap()
                .serve_at(phonewave_pushd::dbus_api::DISTRIBUTOR_PATH, dist)
                .unwrap()
                .serve_at(phonewave_pushd::dbus_api::MANAGEMENT_PATH, mgmt)
                .unwrap()
                .name(phonewave_pushd::dbus_api::DISTRIBUTOR_SERVICE)
                .unwrap()
                .name(phonewave_pushd::dbus_api::MANAGEMENT_SERVICE)
                .unwrap()
                .build()
                .await
                .unwrap();
            let daemon = Daemon::new(
                cfg,
                None,
                State::default(),
                None,
                phonewave_pushd::connector::DbusConnector::new(conn.clone()),
                Some(phonewave_pushd::daemon::ManagementBus {
                    connection: conn,
                    snapshot,
                }),
                None,
            );
            daemon
                .run(cmd_rx, life_rx)
                .or(async {
                    let _ = stop_rx.recv().await;
                })
                .await;
        });
    });

    async_io::block_on(async move {
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let client_conn = Builder::address(bus_addr.as_str())
            .unwrap()
            .name("org.example.DbusApp")
            .unwrap()
            .serve_at(
                phonewave_pushd::connector::CONNECTOR_PATH,
                TestConnector { events: ev_tx },
            )
            .unwrap()
            .build()
            .await
            .unwrap();

        // Wait briefly for the daemon to own its well-known names on the private bus.
        let dbus = zbus::fdo::DBusProxy::new(&client_conn).await.unwrap();
        let dist_name =
            zbus::names::BusName::try_from(phonewave_pushd::dbus_api::DISTRIBUTOR_SERVICE).unwrap();
        for _ in 0..50 {
            if dbus
                .name_has_owner(dist_name.clone())
                .await
                .unwrap_or(false)
            {
                break;
            }
            Timer::after(Duration::from_millis(20)).await;
        }

        let mut args: HashMap<&str, ZValue<'_>> = HashMap::new();
        args.insert("service", ZValue::from("org.example.DbusApp"));
        args.insert("token", ZValue::from("dbus-tok-1"));
        args.insert("description", ZValue::from("Real D-Bus test app"));
        let reply = client_conn
            .call_method(
                Some(phonewave_pushd::dbus_api::DISTRIBUTOR_SERVICE),
                phonewave_pushd::dbus_api::DISTRIBUTOR_PATH,
                Some(phonewave_pushd::dbus_api::DISTRIBUTOR_INTERFACE),
                "Register",
                &(args,),
            )
            .await
            .unwrap();
        let body: HashMap<String, OwnedValue> = reply.body().deserialize().unwrap();
        let success = String::try_from(body["success"].try_clone().unwrap()).unwrap();
        assert_eq!(success, "REGISTRATION_SUCCEEDED");

        let _hello = recv_timeout(&server.incoming, 5).await;
        let reg = recv_timeout(&server.incoming, 5).await;
        let ch_id = reg["channelID"].as_str().unwrap().to_owned();

        assert_eq!(
            recv_timeout(&ev_rx, 5).await,
            SinkEvent::NewEndpoint {
                service: "org.example.DbusApp".into(),
                token: "dbus-tok-1".into(),
                endpoint: format!("https://mock-autopush.test/wpush/v2/{ch_id}"),
            }
        );

        // Push a real message and verify Connector2.Message receives exact bytes over D-Bus.
        server
            .outgoing
            .send(json!({
                "messageType": "notification",
                "channelID": ch_id,
                "version": "dbus-v1",
                "data": URL_SAFE_NO_PAD.encode(b"hello-over-dbus")
            }))
            .await
            .unwrap();

        assert_eq!(
            recv_timeout(&ev_rx, 5).await,
            SinkEvent::Message {
                service: "org.example.DbusApp".into(),
                token: "dbus-tok-1".into(),
                payload: b"hello-over-dbus".to_vec(),
                id: "dbus-v1".into(),
            }
        );

        // Inspect org.denialwm.Push1 properties and revoke the app via Settings API.
        let props_reply = client_conn
            .call_method(
                Some(phonewave_pushd::dbus_api::MANAGEMENT_SERVICE),
                phonewave_pushd::dbus_api::MANAGEMENT_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &(phonewave_pushd::dbus_api::MANAGEMENT_INTERFACE,),
            )
            .await
            .unwrap();
        let props: HashMap<String, OwnedValue> = props_reply.body().deserialize().unwrap();
        assert_eq!(
            u32::try_from(props["RegistrationCount"].try_clone().unwrap()).unwrap(),
            1
        );
        assert_eq!(
            String::try_from(props["Status"].try_clone().unwrap()).unwrap(),
            "connected"
        );

        client_conn
            .call_method(
                Some(phonewave_pushd::dbus_api::MANAGEMENT_SERVICE),
                phonewave_pushd::dbus_api::MANAGEMENT_PATH,
                Some(phonewave_pushd::dbus_api::MANAGEMENT_INTERFACE),
                "Revoke",
                &("dbus-tok-1",),
            )
            .await
            .unwrap();

        assert_eq!(
            recv_timeout(&ev_rx, 5).await,
            SinkEvent::Unregistered {
                service: "org.example.DbusApp".into(),
                token: "dbus-tok-1".into(),
            }
        );

        let _ = stop_tx.send(()).await;
    });

    daemon_thread.join().unwrap();
    let _ = bus_proc.kill();
    let _ = bus_proc.wait();
}

#[test]
#[ignore = "connects to live wss://push.services.mozilla.com/"]
fn live_mozilla_autopush_handshake_and_register() {
    use phonewave_pushd::backend::SessionEvent;
    use phonewave_pushd::backend::autopush::AutopushSession;
    use phonewave_pushd::config::DEFAULT_AUTOPUSH_URL;

    async_io::block_on(async {
        let (mut session, hello) = AutopushSession::connect(DEFAULT_AUTOPUSH_URL, None)
            .await
            .expect("connect to Mozilla Autopush");
        assert!(!hello.uaid.is_empty());

        let channel_id = Uuid::new_v4().to_string();
        session
            .send_register(&channel_id, None)
            .await
            .expect("send register");
        match session.next_event().await {
            SessionEvent::Registered {
                channel_id: got_ch,
                endpoint,
            } => {
                assert_eq!(got_ch, channel_id);
                assert!(
                    endpoint.starts_with("https://"),
                    "unexpected endpoint: {endpoint}"
                );
                eprintln!("LIVE AUTOPUSH OK: uaid={} endpoint={endpoint}", hello.uaid);
            }
            other => panic!("unexpected Autopush reply: {other:?}"),
        }

        session
            .send_unregister(&channel_id)
            .await
            .expect("send unregister");
        session.close().await;
    });
}
