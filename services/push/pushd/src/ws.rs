//! Async WebSocket transport over `async-io` + `rustls` (ring) with mobile TCP tuning.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_io::{Async, Timer};
use async_tungstenite::WebSocketStream;
use async_tungstenite::tungstenite::client::IntoClientRequest;
use async_tungstenite::tungstenite::http::HeaderValue;
use async_tungstenite::tungstenite::http::header::{AUTHORIZATION, USER_AGENT};
use async_tungstenite::tungstenite::protocol::WebSocketConfig;
use futures_lite::FutureExt;
use futures_lite::io::{AsyncRead, AsyncWrite};
use futures_rustls::TlsConnector;
use futures_rustls::client::TlsStream;
use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const USER_AGENT_VALUE: &str = "phonewave-pushd/0.1 (https://github.com/denialwm/phonewave)";
/// Maximum WebSocket message size accepted from a push server (64 KiB).
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
/// Linux TCP_USER_TIMEOUT in milliseconds: fail dead NAT sockets quickly on wake.
const TCP_USER_TIMEOUT_MS: libc::c_int = 20_000;
const TCP_KEEPIDLE_SECS: libc::c_int = 180;
const TCP_KEEPINTVL_SECS: libc::c_int = 15;
const TCP_KEEPCNT: libc::c_int = 3;

pub type PushWebSocket = WebSocketStream<WsStream>;

pub enum WsStream {
    Plain(Async<TcpStream>),
    Tls(Box<TlsStream<Async<TcpStream>>>),
}

impl AsyncRead for WsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_close(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_close(cx),
        }
    }
}

fn tls_client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    Arc::clone(CONFIG.get_or_init(|| {
        // Keep the pure-C/asm `ring` provider so aarch64 cross-builds stay self-contained.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore::empty();
        // Load both OS CA certificates (for self-hosted ntfy with local CAs) and webpki-roots.
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(cfg)
    }))
}

fn configure_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let fd = stream.as_raw_fd();
    let one: libc::c_int = 1;
    let keepidle = TCP_KEEPIDLE_SECS;
    let keepintvl = TCP_KEEPINTVL_SECS;
    let keepcnt = TCP_KEEPCNT;
    let user_timeout = TCP_USER_TIMEOUT_MS;
    // SAFETY: `fd` is a valid open TCP socket descriptor and each value has the exact
    // C integer layout required by Linux setsockopt for these options.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_KEEPALIVE,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPIDLE,
            (&raw const keepidle).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPINTVL,
            (&raw const keepintvl).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPCNT,
            (&raw const keepcnt).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_USER_TIMEOUT,
            (&raw const user_timeout).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

async fn resolve_addrs(host: String, port: u16) -> Result<Vec<SocketAddr>, String> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let result = (host.as_str(), port)
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<_>>())
            .map_err(|e| format!("DNS resolution failed for {host}:{port}: {e}"));
        let _ = tx.send_blocking(result);
    });
    rx.recv()
        .await
        .map_err(|_| "DNS resolver worker exited unexpectedly".to_owned())?
}

async fn connect_tcp(host: &str, port: u16) -> Result<Async<TcpStream>, String> {
    let addrs = resolve_addrs(host.to_owned(), port).await?;
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {host}:{port}"));
    }
    let mut last_err = String::from("connection failed");
    for addr in addrs {
        match Async::<TcpStream>::connect(addr).await {
            Ok(stream) => {
                configure_tcp(stream.get_ref());
                return Ok(stream);
            }
            Err(err) => {
                last_err = format!("TCP connect to {addr} failed: {err}");
            }
        }
    }
    Err(last_err)
}

/// Connects to a `ws://` or `wss://` endpoint with optional `Authorization` header.
pub async fn connect_websocket(
    url_str: &str,
    auth_header: Option<&str>,
) -> Result<PushWebSocket, String> {
    let fut = connect_websocket_inner(url_str, auth_header);
    let timeout = async {
        Timer::after(CONNECT_TIMEOUT).await;
        Err(format!(
            "WebSocket connect timed out after {}s",
            CONNECT_TIMEOUT.as_secs()
        ))
    };
    fut.or(timeout).await
}

async fn connect_websocket_inner(
    url_str: &str,
    auth_header: Option<&str>,
) -> Result<PushWebSocket, String> {
    let parsed = Url::parse(url_str).map_err(|e| format!("invalid WebSocket URL: {e}"))?;
    let is_tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => return Err(format!("unsupported WebSocket scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "WebSocket URL missing host".to_owned())?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "WebSocket URL missing port".to_owned())?;

    let tcp = connect_tcp(host, port).await?;
    let stream = if is_tls {
        let server_name = ServerName::try_from(host.to_owned())
            .map_err(|_| format!("invalid TLS server name: {host}"))?;
        let connector = TlsConnector::from(tls_client_config());
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("TLS handshake failed for {host}: {e}"))?;
        WsStream::Tls(Box::new(tls))
    } else {
        WsStream::Plain(tcp)
    };

    let mut request = url_str
        .into_client_request()
        .map_err(|e| format!("failed to build WebSocket request: {e}"))?;
    request
        .headers_mut()
        .insert(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
    if let Some(auth) = auth_header {
        let value = HeaderValue::from_str(auth)
            .map_err(|e| format!("invalid Authorization header: {e}"))?;
        request.headers_mut().insert(AUTHORIZATION, value);
    }

    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));

    let (ws, _response) =
        async_tungstenite::client_async_with_config(request, stream, Some(ws_config))
            .await
            .map_err(|e| format!("WebSocket handshake failed: {e}"))?;
    Ok(ws)
}
