//! Core state machine coordinating D-Bus requests, backend sessions, sleep/network lifecycle,
//! and delivery to `org.unifiedpush.Connector2` clients.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use async_io::Timer;
use futures_lite::FutureExt;
use zbus::Connection;

use crate::backend::autopush::AutopushSession;
use crate::backend::ntfy::{self, NtfySession};
use crate::backend::{IncomingPush, SessionEvent};
use crate::config::{BackendKind, Config};
use crate::connector::{ConnectorSink, DeliveryOutcome};
use crate::dbus_api::{
    CallerInfo, Command, ConfigPatch, ManagementSnapshot, RegisterReply, flatpak_owns_service,
    publish_snapshot,
};
use crate::lifecycle::{LifecycleEvent, acquire_delivery_sleep_lock};
use crate::state::{Registration, State, new_autopush_channel_id, new_ntfy_topic, unix_now};
use crate::validation::{
    sanitize_description, validate_service_name, validate_token, validate_vapid,
};

const BACKOFF_STEPS: [Duration; 6] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
const AUTOPUSH_PING_INTERVAL: Duration = Duration::from_secs(240);
const NTFY_PING_INTERVAL: Duration = Duration::from_secs(120);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);
const RESUME_PONG_TIMEOUT: Duration = Duration::from_secs(8);
const AUTOPUSH_REGISTER_TIMEOUT: Duration = Duration::from_secs(12);

enum LiveSession {
    Autopush(AutopushSession),
    Ntfy(NtfySession),
}

impl LiveSession {
    async fn next_event(&mut self) -> SessionEvent {
        match self {
            Self::Autopush(s) => s.next_event().await,
            Self::Ntfy(s) => s.next_event().await,
        }
    }

    async fn send_ping(&mut self) -> Result<(), String> {
        match self {
            Self::Autopush(s) => s.send_ping().await,
            Self::Ntfy(s) => s.send_ping().await,
        }
    }

    async fn close(&mut self) {
        match self {
            Self::Autopush(s) => s.close().await,
            Self::Ntfy(s) => s.close().await,
        }
    }

    fn ping_interval(&self) -> Duration {
        match self {
            Self::Autopush(_) => AUTOPUSH_PING_INTERVAL,
            Self::Ntfy(_) => NTFY_PING_INTERVAL,
        }
    }
}

struct PendingAutopushReg {
    token: String,
    reply: Option<Sender<RegisterReply>>,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusKind {
    Disabled,
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Error,
}

impl StatusKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Error => "error",
        }
    }
}

enum WakeEvent {
    Command(Option<Command>),
    Lifecycle(Option<LifecycleEvent>),
    Session(SessionEvent),
    Timer,
}

pub struct ManagementBus {
    pub connection: Connection,
    pub snapshot: Arc<Mutex<ManagementSnapshot>>,
}

pub struct Daemon<S: ConnectorSink> {
    config: Config,
    config_path: Option<PathBuf>,
    state: State,
    state_path: Option<PathBuf>,
    sink: S,
    management: Option<ManagementBus>,
    system_bus: Option<Connection>,
    session: Option<LiveSession>,
    network_online: bool,
    suspended: bool,
    status: StatusKind,
    last_error: String,
    backoff_step: usize,
    reconnect_at: Option<Instant>,
    next_ping_at: Option<Instant>,
    pong_deadline: Option<Instant>,
    pending_regs: HashMap<String, PendingAutopushReg>,
}

impl<S: ConnectorSink> Daemon<S> {
    pub fn new(
        config: Config,
        config_path: Option<PathBuf>,
        state: State,
        state_path: Option<PathBuf>,
        sink: S,
        management: Option<ManagementBus>,
        system_bus: Option<Connection>,
    ) -> Self {
        let status = if !config.enabled {
            StatusKind::Disabled
        } else {
            StatusKind::Idle
        };
        Self {
            config,
            config_path,
            state,
            state_path,
            sink,
            management,
            system_bus,
            session: None,
            network_online: true,
            suspended: false,
            status,
            last_error: String::new(),
            backoff_step: 0,
            reconnect_at: None,
            next_ping_at: None,
            pong_deadline: None,
            pending_regs: HashMap::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    fn should_be_connected(&self) -> bool {
        self.config.enabled
            && self.network_online
            && !self.suspended
            && !self.state.registrations.is_empty()
    }

    fn build_snapshot(&self) -> ManagementSnapshot {
        ManagementSnapshot {
            enabled: self.config.enabled,
            backend: self.config.backend.as_str().to_owned(),
            server_url: self.config.active_server_url().to_owned(),
            has_auth_token: self.config.has_auth_token(),
            connected: self.session.is_some(),
            status: self.status.as_str().to_owned(),
            last_error: self.last_error.clone(),
            registrations: self.state.registrations.values().cloned().collect(),
        }
    }

    async fn publish_management(&self) {
        let Some(mgmt) = &self.management else {
            return;
        };
        publish_snapshot(&mgmt.connection, &mgmt.snapshot, self.build_snapshot()).await;
    }

    fn save_config(&self) {
        if let Some(path) = &self.config_path
            && let Err(err) = self.config.save(path)
        {
            eprintln!("phonewave-pushd: failed to save config: {err}");
        }
    }

    fn save_state(&self) {
        if let Some(path) = &self.state_path
            && let Err(err) = self.state.save(path)
        {
            eprintln!("phonewave-pushd: failed to save state: {err}");
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Option<Instant>| {
            if let Some(t) = t {
                earliest = Some(match earliest {
                    Some(cur) => cur.min(t),
                    None => t,
                });
            }
        };
        consider(self.reconnect_at);
        consider(self.next_ping_at);
        consider(self.pong_deadline);
        for pending in self.pending_regs.values() {
            consider(Some(pending.deadline));
        }
        earliest
    }

    /// Runs the daemon until the command channel closes.
    pub async fn run(mut self, commands: Receiver<Command>, lifecycle: Receiver<LifecycleEvent>) {
        self.publish_management().await;
        if self.should_be_connected() {
            self.connect_backend(false).await;
        }

        loop {
            let wake = self.next_wake(&commands, &lifecycle).await;
            match wake {
                WakeEvent::Command(Some(cmd)) => self.handle_command(cmd).await,
                WakeEvent::Command(None) => break,
                WakeEvent::Lifecycle(Some(ev)) => self.handle_lifecycle(ev).await,
                WakeEvent::Lifecycle(None) => {}
                WakeEvent::Session(ev) => self.handle_session_event(ev).await,
                WakeEvent::Timer => self.handle_timers().await,
            }
        }

        if let Some(mut session) = self.session.take() {
            session.close().await;
        }
    }

    async fn next_wake(
        &mut self,
        commands: &Receiver<Command>,
        lifecycle: &Receiver<LifecycleEvent>,
    ) -> WakeEvent {
        let deadline = self.next_deadline();
        let cmd_fut = async { WakeEvent::Command(commands.recv().await.ok()) };
        let life_fut = async {
            if lifecycle.is_closed() {
                std::future::pending::<WakeEvent>().await
            } else {
                WakeEvent::Lifecycle(lifecycle.recv().await.ok())
            }
        };
        let timer_fut = async {
            match deadline {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    Timer::after(wait).await;
                    WakeEvent::Timer
                }
                None => std::future::pending::<WakeEvent>().await,
            }
        };
        if let Some(session) = self.session.as_mut() {
            let sess_fut = async { WakeEvent::Session(session.next_event().await) };
            cmd_fut.or(life_fut).or(sess_fut).or(timer_fut).await
        } else {
            cmd_fut.or(life_fut).or(timer_fut).await
        }
    }

    async fn handle_timers(&mut self) {
        let now = Instant::now();

        // Expire pending Autopush registrations that timed out.
        let expired: Vec<String> = self
            .pending_regs
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(ch, _)| ch.clone())
            .collect();
        for channel_id in expired {
            if let Some(pending) = self.pending_regs.remove(&channel_id)
                && let Some(reply) = pending.reply
            {
                let _ = reply.send(RegisterReply::Failed("NETWORK")).await;
            }
        }

        // Check pong deadline first: a missed pong means the NAT session died.
        if self.pong_deadline.is_some_and(|d| d <= now) {
            self.pong_deadline = None;
            self.drop_session("keepalive ping timed out").await;
            return;
        }

        // Send periodic keepalive ping if session has been quiet.
        if self.next_ping_at.is_some_and(|d| d <= now) && self.pong_deadline.is_none() {
            self.send_keepalive_ping(PONG_TIMEOUT).await;
        }

        // Attempt scheduled reconnect.
        if self.reconnect_at.is_some_and(|d| d <= now) {
            self.reconnect_at = None;
            if self.should_be_connected() && self.session.is_none() {
                self.connect_backend(false).await;
            }
        }
    }

    async fn send_keepalive_ping(&mut self, timeout: Duration) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let ping_interval = session.ping_interval();
        match session.send_ping().await {
            Ok(()) => {
                let now = Instant::now();
                self.next_ping_at = Some(now + ping_interval);
                self.pong_deadline = Some(now + timeout);
            }
            Err(err) => {
                self.drop_session(&err).await;
            }
        }
    }

    async fn handle_lifecycle(&mut self, event: LifecycleEvent) {
        match event {
            LifecycleEvent::Suspending => {
                self.suspended = true;
                self.pong_deadline = None;
            }
            LifecycleEvent::Resumed => {
                self.suspended = false;
                if self.session.is_some() {
                    // Verify whether carrier/Wi-Fi NAT survived s2idle.
                    self.send_keepalive_ping(RESUME_PONG_TIMEOUT).await;
                } else if self.should_be_connected() {
                    self.backoff_step = 0;
                    self.reconnect_at = None;
                    self.connect_backend(false).await;
                }
            }
            LifecycleEvent::NetworkChanged { online } => {
                self.network_online = online;
                if !online {
                    if let Some(mut session) = self.session.take() {
                        session.close().await;
                    }
                    self.next_ping_at = None;
                    self.pong_deadline = None;
                    self.reconnect_at = None;
                    self.fail_pending_regs("NETWORK").await;
                    self.status = if !self.config.enabled {
                        StatusKind::Disabled
                    } else if self.state.registrations.is_empty() {
                        StatusKind::Idle
                    } else {
                        StatusKind::Reconnecting
                    };
                    self.last_error = "Network offline".into();
                    self.publish_management().await;
                } else {
                    self.backoff_step = 0;
                    if self.session.is_some() {
                        // Wi-Fi <-> cellular handoff: probe immediately so dead sockets reset fast.
                        self.send_keepalive_ping(RESUME_PONG_TIMEOUT).await;
                    } else if self.should_be_connected() {
                        self.reconnect_at = None;
                        self.connect_backend(false).await;
                    }
                }
            }
        }
    }

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Register {
                service,
                token,
                description,
                vapid,
                caller,
                reply,
            } => {
                self.handle_register(service, token, description, vapid, caller, reply)
                    .await;
            }
            Command::Unregister {
                token,
                caller,
                reply,
            } => {
                self.handle_unregister(token, caller).await;
                let _ = reply.send(()).await;
            }
            Command::Configure { patch, reply } => {
                let result = self.handle_configure(patch).await;
                let _ = reply.send(result).await;
            }
            Command::Revoke { token, reply } => {
                let result = self.handle_revoke(&token).await;
                let _ = reply.send(result).await;
            }
            Command::Reconnect => {
                self.backoff_step = 0;
                self.reconnect_at = None;
                if let Some(mut session) = self.session.take() {
                    session.close().await;
                }
                self.next_ping_at = None;
                self.pong_deadline = None;
                if self.should_be_connected() {
                    self.connect_backend(false).await;
                } else {
                    self.update_idle_status().await;
                }
            }
        }
    }

    async fn handle_register(
        &mut self,
        service: String,
        token: String,
        description: String,
        vapid: Option<String>,
        caller: CallerInfo,
        reply: Sender<RegisterReply>,
    ) {
        if !self.config.enabled {
            let _ = reply.send(RegisterReply::Failed("ACTION_REQUIRED")).await;
            return;
        }
        if validate_service_name(&service).is_err() || validate_token(&token).is_err() {
            let _ = reply.send(RegisterReply::Failed("INTERNAL_ERROR")).await;
            return;
        }
        let vapid = match vapid {
            Some(raw) => match validate_vapid(&raw) {
                Ok(canonical) => Some(canonical),
                Err(_) => {
                    let _ = reply.send(RegisterReply::Failed("INTERNAL_ERROR")).await;
                    return;
                }
            },
            None => None,
        };
        let description = sanitize_description(if description.is_empty() {
            None
        } else {
            Some(description.as_str())
        });

        // Re-registration or ownership check for an existing token.
        if let Some(existing) = self.state.registrations.get(&token).cloned() {
            if existing.service != service {
                let _ = reply.send(RegisterReply::Failed("UNAUTHORIZED")).await;
                return;
            }
            if let Some(owner) = &existing.owner_app_id
                && caller.flatpak_app_id.as_deref() != Some(owner.as_str())
            {
                let _ = reply.send(RegisterReply::Failed("UNAUTHORIZED")).await;
                return;
            }
            let vapid_changed = existing.vapid != vapid;
            if !vapid_changed && !existing.endpoint.is_empty() {
                if let Some(reg) = self.state.registrations.get_mut(&token)
                    && !description.is_empty()
                {
                    reg.description = description;
                }
                self.save_state();
                self.publish_management().await;
                let _ = reply.send(RegisterReply::Succeeded).await;
                let _ = self
                    .sink
                    .new_endpoint(&existing.service, &existing.token, &existing.endpoint)
                    .await;
                self.flush_pending(&token, &existing.service).await;
                if self.session.is_none() && self.should_be_connected() {
                    self.connect_backend(false).await;
                }
                return;
            }
            // If VAPID changed on Autopush, retire the old channel before allocating a new one.
            if self.config.backend == BackendKind::Autopush
                && !existing.backend_id.is_empty()
                && let Some(LiveSession::Autopush(s)) = self.session.as_mut()
            {
                let _ = s.send_unregister(&existing.backend_id).await;
            }
        }

        match self.config.backend {
            BackendKind::Ntfy => {
                let topic = self
                    .state
                    .registrations
                    .get(&token)
                    .map(|r| r.backend_id.clone())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(new_ntfy_topic);
                let endpoint = ntfy::endpoint_url(&self.config.ntfy_url, &topic);
                let created_at = self
                    .state
                    .registrations
                    .get(&token)
                    .map(|r| r.created_at)
                    .unwrap_or_else(unix_now);
                let prev_stats = self
                    .state
                    .registrations
                    .get(&token)
                    .map(|r| (r.last_message_at, r.message_count))
                    .unwrap_or((0, 0));
                self.state.registrations.insert(
                    token.clone(),
                    Registration {
                        token: token.clone(),
                        service: service.clone(),
                        description,
                        vapid,
                        backend_id: topic,
                        endpoint: endpoint.clone(),
                        owner_app_id: caller.flatpak_app_id,
                        created_at,
                        last_message_at: prev_stats.0,
                        message_count: prev_stats.1,
                    },
                );
                self.save_state();
                self.publish_management().await;
                let _ = reply.send(RegisterReply::Succeeded).await;
                let _ = self.sink.new_endpoint(&service, &token, &endpoint).await;
                self.flush_pending(&token, &service).await;
                // Reconnect ntfy WebSocket so the new topic is subscribed.
                self.ensure_ntfy_topics_synced().await;
            }
            BackendKind::Autopush => {
                if !self.network_online {
                    let _ = reply.send(RegisterReply::Failed("NETWORK")).await;
                    return;
                }
                if self.session.is_none() {
                    self.connect_backend(true).await;
                }
                let Some(LiveSession::Autopush(s)) = self.session.as_mut() else {
                    let _ = reply.send(RegisterReply::Failed("NETWORK")).await;
                    self.publish_management().await;
                    return;
                };
                let channel_id = new_autopush_channel_id();
                let created_at = self
                    .state
                    .registrations
                    .get(&token)
                    .map(|r| r.created_at)
                    .unwrap_or_else(unix_now);
                let prev_stats = self
                    .state
                    .registrations
                    .get(&token)
                    .map(|r| (r.last_message_at, r.message_count))
                    .unwrap_or((0, 0));
                if let Err(err) = s.send_register(&channel_id, vapid.as_deref()).await {
                    let _ = reply.send(RegisterReply::Failed("NETWORK")).await;
                    self.drop_session(&err).await;
                    return;
                }
                let reg = Registration {
                    token: token.clone(),
                    service,
                    description,
                    vapid,
                    backend_id: channel_id.clone(),
                    endpoint: String::new(),
                    owner_app_id: caller.flatpak_app_id,
                    created_at,
                    last_message_at: prev_stats.0,
                    message_count: prev_stats.1,
                };
                self.state.registrations.insert(token.clone(), reg);
                self.pending_regs.insert(
                    channel_id,
                    PendingAutopushReg {
                        token,
                        reply: Some(reply),
                        deadline: Instant::now() + AUTOPUSH_REGISTER_TIMEOUT,
                    },
                );
            }
        }
    }

    async fn handle_unregister(&mut self, token: String, caller: CallerInfo) {
        let Some(existing) = self.state.registrations.get(&token) else {
            return;
        };
        if let Some(app_id) = &caller.flatpak_app_id
            && !flatpak_owns_service(app_id, &existing.service)
        {
            return;
        }
        if let Some(owner) = &existing.owner_app_id
            && caller.flatpak_app_id.as_deref() != Some(owner.as_str())
        {
            return;
        }
        let _ = self.remove_registration(&token).await;
    }

    async fn handle_revoke(&mut self, token: &str) -> Result<(), String> {
        if !self.state.registrations.contains_key(token) {
            return Err("unknown registration token".into());
        }
        self.remove_registration(token).await;
        Ok(())
    }

    async fn remove_registration(&mut self, token: &str) {
        let Some(reg) = self.state.registrations.remove(token) else {
            return;
        };
        self.state.drop_pending(token);
        self.pending_regs.retain(|_, p| p.token != token);
        self.save_state();

        if self.config.backend == BackendKind::Autopush
            && !reg.backend_id.is_empty()
            && let Some(LiveSession::Autopush(s)) = self.session.as_mut()
        {
            let _ = s.send_unregister(&reg.backend_id).await;
        }

        let _ = self.sink.unregistered(&reg.service, &reg.token).await;

        if self.state.registrations.is_empty() {
            if let Some(mut session) = self.session.take() {
                session.close().await;
            }
            self.next_ping_at = None;
            self.pong_deadline = None;
            self.reconnect_at = None;
            self.update_idle_status().await;
        } else if self.config.backend == BackendKind::Ntfy {
            self.ensure_ntfy_topics_synced().await;
            self.publish_management().await;
        } else {
            self.publish_management().await;
        }
    }

    async fn handle_configure(&mut self, patch: ConfigPatch) -> Result<(), String> {
        let prev = self.config.clone();
        let mut next = self.config.clone();

        if let Some(enabled) = patch.enabled {
            next.enabled = enabled;
        }
        if let Some(backend) = patch.backend {
            next.backend = backend;
        }
        if let Some(url) = patch.server_url {
            match next.backend {
                BackendKind::Autopush => next.autopush_url = url,
                BackendKind::Ntfy => next.ntfy_url = url,
            }
        }
        if patch.clear_auth_token {
            next.ntfy_auth_token = None;
        } else if let Some(token) = patch.auth_token {
            next.ntfy_auth_token = Some(token);
        }
        next.validate()?;

        let endpoints_changed = prev.endpoints_changed(&next);
        let auth_changed = prev.ntfy_auth_token != next.ntfy_auth_token;
        self.config = next;
        self.save_config();

        if !self.config.enabled {
            if let Some(mut session) = self.session.take() {
                session.close().await;
            }
            self.next_ping_at = None;
            self.pong_deadline = None;
            self.reconnect_at = None;
            self.fail_pending_regs("ACTION_REQUIRED").await;
            self.status = StatusKind::Disabled;
            self.last_error.clear();
            self.publish_management().await;
            return Ok(());
        }

        if endpoints_changed {
            // Best-effort unregister on old Autopush session before switching away.
            if prev.backend == BackendKind::Autopush
                && let Some(LiveSession::Autopush(s)) = self.session.as_mut()
            {
                for reg in self.state.registrations.values() {
                    if !reg.backend_id.is_empty() {
                        let _ = s.send_unregister(&reg.backend_id).await;
                    }
                }
            }
            if let Some(mut session) = self.session.take() {
                session.close().await;
            }
            self.next_ping_at = None;
            self.pong_deadline = None;
            self.reconnect_at = None;
            self.fail_pending_regs("INTERNAL_ERROR").await;
            self.state.reset_backend_bindings();

            match self.config.backend {
                BackendKind::Ntfy => {
                    let mut notify = Vec::new();
                    for reg in self.state.registrations.values_mut() {
                        let topic = new_ntfy_topic();
                        let endpoint = ntfy::endpoint_url(&self.config.ntfy_url, &topic);
                        reg.backend_id = topic;
                        reg.endpoint = endpoint.clone();
                        notify.push((reg.service.clone(), reg.token.clone(), endpoint));
                    }
                    self.save_state();
                    for (service, token, endpoint) in notify {
                        let _ = self.sink.new_endpoint(&service, &token, &endpoint).await;
                    }
                }
                BackendKind::Autopush => {
                    for reg in self.state.registrations.values_mut() {
                        reg.backend_id = new_autopush_channel_id();
                        reg.endpoint.clear();
                    }
                    self.save_state();
                }
            }
            self.backoff_step = 0;
            if self.should_be_connected() {
                self.connect_backend(false).await;
            } else {
                self.update_idle_status().await;
            }
            return Ok(());
        }

        if auth_changed && self.config.backend == BackendKind::Ntfy {
            if let Some(mut session) = self.session.take() {
                session.close().await;
            }
            self.backoff_step = 0;
            self.reconnect_at = None;
            if self.should_be_connected() {
                self.connect_backend(false).await;
            } else {
                self.update_idle_status().await;
            }
            return Ok(());
        }

        if self.session.is_none() && self.should_be_connected() {
            self.backoff_step = 0;
            self.reconnect_at = None;
            self.connect_backend(false).await;
        } else {
            self.publish_management().await;
        }
        Ok(())
    }

    async fn connect_backend(&mut self, allow_empty: bool) {
        if !self.config.enabled {
            self.status = StatusKind::Disabled;
            self.publish_management().await;
            return;
        }
        if !allow_empty && self.state.registrations.is_empty() {
            self.update_idle_status().await;
            return;
        }
        if !self.network_online || self.suspended {
            self.status = StatusKind::Reconnecting;
            self.publish_management().await;
            return;
        }

        self.status = StatusKind::Connecting;
        self.publish_management().await;

        match self.config.backend {
            BackendKind::Autopush => {
                match AutopushSession::connect(
                    &self.config.autopush_url,
                    self.state.autopush_uaid.as_deref(),
                )
                .await
                {
                    Ok((mut session, hello)) => {
                        let need_reregister_all =
                            hello.uaid_changed || self.state.autopush_uaid.is_none();
                        self.state.autopush_uaid = Some(hello.uaid);
                        self.save_state();

                        // Register any channels missing an endpoint (or all channels if UAID reset).
                        let channels_to_register: Vec<(String, String, Option<String>)> = self
                            .state
                            .registrations
                            .values_mut()
                            .filter(|r| need_reregister_all || r.endpoint.is_empty())
                            .map(|r| {
                                if r.backend_id.is_empty() {
                                    r.backend_id = new_autopush_channel_id();
                                }
                                (r.backend_id.clone(), r.token.clone(), r.vapid.clone())
                            })
                            .collect();

                        for (channel_id, token, vapid) in channels_to_register {
                            if let Err(err) =
                                session.send_register(&channel_id, vapid.as_deref()).await
                            {
                                eprintln!("phonewave-pushd: Autopush re-register failed: {err}");
                                session.close().await;
                                self.schedule_reconnect(err).await;
                                return;
                            }
                            self.pending_regs.insert(
                                channel_id,
                                PendingAutopushReg {
                                    token,
                                    reply: None,
                                    deadline: Instant::now() + AUTOPUSH_REGISTER_TIMEOUT,
                                },
                            );
                        }

                        self.backoff_step = 0;
                        self.reconnect_at = None;
                        self.last_error.clear();
                        self.status = StatusKind::Connected;
                        self.next_ping_at = Some(Instant::now() + AUTOPUSH_PING_INTERVAL);
                        self.pong_deadline = None;
                        self.session = Some(LiveSession::Autopush(session));
                        self.publish_management().await;
                    }
                    Err(err) => {
                        self.schedule_reconnect(err).await;
                    }
                }
            }
            BackendKind::Ntfy => {
                let topics = self.current_ntfy_topics();
                if topics.is_empty() {
                    self.update_idle_status().await;
                    return;
                }
                match NtfySession::connect(
                    &self.config.ntfy_url,
                    topics,
                    self.config.ntfy_auth_token.as_deref(),
                    self.state.ntfy_last_id.as_deref(),
                )
                .await
                {
                    Ok(session) => {
                        self.backoff_step = 0;
                        self.reconnect_at = None;
                        self.last_error.clear();
                        self.status = StatusKind::Connected;
                        self.next_ping_at = Some(Instant::now() + NTFY_PING_INTERVAL);
                        self.pong_deadline = None;
                        self.session = Some(LiveSession::Ntfy(session));
                        self.publish_management().await;
                    }
                    Err(err) => {
                        self.schedule_reconnect(err).await;
                    }
                }
            }
        }
    }

    fn current_ntfy_topics(&self) -> Vec<String> {
        let mut topics: Vec<String> = self
            .state
            .registrations
            .values()
            .filter(|r| !r.backend_id.is_empty())
            .map(|r| r.backend_id.clone())
            .collect();
        topics.sort();
        topics.dedup();
        topics
    }

    async fn ensure_ntfy_topics_synced(&mut self) {
        if self.config.backend != BackendKind::Ntfy || !self.should_be_connected() {
            return;
        }
        let wanted = self.current_ntfy_topics();
        let already_synced = match &self.session {
            Some(LiveSession::Ntfy(s)) => s.topics() == wanted.as_slice(),
            _ => false,
        };
        if already_synced {
            return;
        }
        if let Some(mut old) = self.session.take() {
            old.close().await;
        }
        self.next_ping_at = None;
        self.pong_deadline = None;
        self.backoff_step = 0;
        self.reconnect_at = None;
        self.connect_backend(false).await;
    }

    async fn handle_session_event(&mut self, event: SessionEvent) {
        // Any frame from the server proves the socket is alive.
        if let Some(session) = &self.session {
            self.next_ping_at = Some(Instant::now() + session.ping_interval());
            self.pong_deadline = None;
        }
        match event {
            SessionEvent::Pong => {}
            SessionEvent::Unregistered { .. } => {}
            SessionEvent::Registered {
                channel_id,
                endpoint,
            } => {
                let pending = self.pending_regs.remove(&channel_id);
                let token = pending.as_ref().map(|p| p.token.clone()).or_else(|| {
                    self.state
                        .find_by_backend_id(&channel_id)
                        .map(|r| r.token.clone())
                });
                let Some(token) = token else {
                    return;
                };
                let service = if let Some(reg) = self.state.registrations.get_mut(&token) {
                    reg.backend_id = channel_id;
                    reg.endpoint = endpoint.clone();
                    reg.service.clone()
                } else {
                    return;
                };
                self.save_state();
                self.publish_management().await;
                if let Some(reply) = pending.and_then(|p| p.reply) {
                    let _ = reply.send(RegisterReply::Succeeded).await;
                }
                let _ = self.sink.new_endpoint(&service, &token, &endpoint).await;
                self.flush_pending(&token, &service).await;
            }
            SessionEvent::RegisterFailed {
                channel_id,
                status,
                error,
            } => {
                eprintln!("phonewave-pushd: Autopush register failed ({status}): {error}");
                if let Some(pending) = self.pending_regs.remove(&channel_id) {
                    if self
                        .state
                        .registrations
                        .get(&pending.token)
                        .is_some_and(|r| r.endpoint.is_empty())
                    {
                        self.state.registrations.remove(&pending.token);
                        self.save_state();
                    }
                    if let Some(reply) = pending.reply {
                        let reason = if status == 401 || status == 403 {
                            "VAPID_REQUIRED"
                        } else {
                            "INTERNAL_ERROR"
                        };
                        let _ = reply.send(RegisterReply::Failed(reason)).await;
                    }
                }
                self.publish_management().await;
            }
            SessionEvent::Push(push) => {
                self.handle_incoming_push(push).await;
            }
            SessionEvent::Closed(reason) => {
                self.drop_session(&reason).await;
            }
        }
    }

    async fn handle_incoming_push(&mut self, push: IncomingPush) {
        if self.config.backend == BackendKind::Ntfy && !push.message_id.is_empty() {
            self.state.ntfy_last_id = Some(push.message_id.clone());
        }

        let Some(reg) = self.state.find_by_backend_id(&push.backend_id).cloned() else {
            // Stale server-side channel with no matching local registration: ack and clean up.
            if let Some(LiveSession::Autopush(s)) = self.session.as_mut() {
                if !push.message_id.is_empty() {
                    let _ = s.send_ack(&push.backend_id, &push.message_id).await;
                }
                let _ = s.send_unregister(&push.backend_id).await;
            }
            return;
        };

        let _sleep_lock = acquire_delivery_sleep_lock(self.system_bus.as_ref()).await;
        let outcome = self
            .sink
            .message(&reg.service, &reg.token, &push.payload, &push.message_id)
            .await;
        drop(_sleep_lock);

        let now = unix_now();
        let should_ack = match outcome {
            DeliveryOutcome::Delivered => {
                self.state.record_message(&reg.token, now);
                self.save_state();
                self.publish_management().await;
                true
            }
            DeliveryOutcome::ServiceUnavailable => {
                self.state
                    .queue_pending(&reg.token, push.message_id.clone(), push.payload, now);
                self.save_state();
                true
            }
            DeliveryOutcome::Failed(err) => {
                eprintln!("phonewave-pushd: delivery to {} failed: {err}", reg.service);
                // On Autopush, omitting ack lets the server retry delivery on reconnect.
                // On ntfy, buffer locally for next registration check.
                if self.config.backend == BackendKind::Ntfy {
                    self.state.queue_pending(
                        &reg.token,
                        push.message_id.clone(),
                        push.payload,
                        now,
                    );
                    self.save_state();
                }
                false
            }
        };

        if should_ack
            && !push.message_id.is_empty()
            && let Some(LiveSession::Autopush(s)) = self.session.as_mut()
            && let Err(err) = s.send_ack(&push.backend_id, &push.message_id).await
        {
            self.drop_session(&err).await;
        }
    }

    async fn flush_pending(&mut self, token: &str, service: &str) {
        let now = unix_now();
        let queued = self.state.drain_pending(token, now);
        if queued.is_empty() {
            return;
        }
        let mut delivered_any = false;
        for msg in queued {
            match self
                .sink
                .message(service, token, &msg.payload, &msg.id)
                .await
            {
                DeliveryOutcome::Delivered => {
                    self.state.record_message(token, now);
                    delivered_any = true;
                }
                DeliveryOutcome::ServiceUnavailable | DeliveryOutcome::Failed(_) => {
                    self.state
                        .queue_pending(token, msg.id, msg.payload, msg.received_at);
                }
            }
        }
        if delivered_any {
            self.save_state();
            self.publish_management().await;
        }
    }

    async fn drop_session(&mut self, reason: &str) {
        if let Some(mut session) = self.session.take() {
            session.close().await;
        }
        self.next_ping_at = None;
        self.pong_deadline = None;
        self.fail_pending_regs("NETWORK").await;
        if self.should_be_connected() {
            self.schedule_reconnect(reason.to_owned()).await;
        } else {
            self.update_idle_status().await;
        }
    }

    async fn schedule_reconnect(&mut self, error: String) {
        eprintln!("phonewave-pushd: upstream disconnected: {error}");
        let delay = BACKOFF_STEPS[self.backoff_step.min(BACKOFF_STEPS.len() - 1)];
        self.backoff_step = self.backoff_step.saturating_add(1);
        self.last_error = error;
        self.status = if self.backoff_step >= BACKOFF_STEPS.len() {
            StatusKind::Error
        } else {
            StatusKind::Reconnecting
        };
        self.reconnect_at = Some(Instant::now() + delay);
        self.publish_management().await;
    }

    async fn update_idle_status(&mut self) {
        self.status = if !self.config.enabled {
            StatusKind::Disabled
        } else {
            StatusKind::Idle
        };
        self.last_error.clear();
        self.publish_management().await;
    }

    async fn fail_pending_regs(&mut self, reason: &'static str) {
        let pending = std::mem::take(&mut self.pending_regs);
        for (_, item) in pending {
            if self
                .state
                .registrations
                .get(&item.token)
                .is_some_and(|r| r.endpoint.is_empty())
            {
                self.state.registrations.remove(&item.token);
            }
            if let Some(reply) = item.reply {
                let _ = reply.send(RegisterReply::Failed(reason)).await;
            }
        }
    }
}
