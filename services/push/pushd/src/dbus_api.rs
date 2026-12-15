//! D-Bus interfaces exposed by `phonewave-pushd`:
//! - `org.unifiedpush.Distributor2` at `/org/unifiedpush/Distributor`
//! - `org.denialwm.Push1` at `/org/denialwm/Push`

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};

use async_channel::Sender;
use zbus::fdo::DBusProxy;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, fdo};

use crate::config::{BackendKind, Config};
use crate::state::Registration;

pub const DISTRIBUTOR_SERVICE: &str = "org.unifiedpush.Distributor.phonewave";
pub const DISTRIBUTOR_PATH: &str = "/org/unifiedpush/Distributor";
pub const DISTRIBUTOR_INTERFACE: &str = "org.unifiedpush.Distributor2";

pub const MANAGEMENT_SERVICE: &str = "org.denialwm.Push";
pub const MANAGEMENT_PATH: &str = "/org/denialwm/Push";
pub const MANAGEMENT_INTERFACE: &str = "org.denialwm.Push1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallerInfo {
    pub sender: String,
    pub flatpak_app_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegisterReply {
    Succeeded,
    Failed(&'static str),
}

impl RegisterReply {
    pub fn into_dbus_map(self) -> HashMap<String, OwnedValue> {
        let mut map = HashMap::new();
        match self {
            Self::Succeeded => {
                if let Ok(v) = OwnedValue::try_from(Value::from("REGISTRATION_SUCCEEDED")) {
                    map.insert("success".into(), v);
                }
            }
            Self::Failed(reason) => {
                if let Ok(v) = OwnedValue::try_from(Value::from("REGISTRATION_FAILED")) {
                    map.insert("success".into(), v);
                }
                if let Ok(v) = OwnedValue::try_from(Value::from(reason)) {
                    map.insert("reason".into(), v);
                }
            }
        }
        map
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConfigPatch {
    pub enabled: Option<bool>,
    pub backend: Option<BackendKind>,
    pub server_url: Option<String>,
    pub auth_token: Option<String>,
    pub clear_auth_token: bool,
}

pub enum Command {
    Register {
        service: String,
        token: String,
        description: String,
        vapid: Option<String>,
        caller: CallerInfo,
        reply: Sender<RegisterReply>,
    },
    Unregister {
        token: String,
        caller: CallerInfo,
        reply: Sender<()>,
    },
    Configure {
        patch: ConfigPatch,
        reply: Sender<Result<(), String>>,
    },
    Revoke {
        token: String,
        reply: Sender<Result<(), String>>,
    },
    Reconnect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagementSnapshot {
    pub enabled: bool,
    pub backend: String,
    pub server_url: String,
    pub has_auth_token: bool,
    pub connected: bool,
    pub status: String,
    pub last_error: String,
    pub registrations: Vec<Registration>,
}

impl ManagementSnapshot {
    pub fn from_config(config: &Config) -> Self {
        Self {
            enabled: config.enabled,
            backend: config.backend.as_str().to_owned(),
            server_url: config.active_server_url().to_owned(),
            has_auth_token: config.has_auth_token(),
            connected: false,
            status: if config.enabled { "idle" } else { "disabled" }.to_owned(),
            last_error: String::new(),
            registrations: Vec::new(),
        }
    }
}

pub struct DistributorInterface {
    commands: Sender<Command>,
}

impl DistributorInterface {
    pub fn new(commands: Sender<Command>) -> Self {
        Self { commands }
    }
}

#[zbus::interface(name = "org.unifiedpush.Distributor2")]
impl DistributorInterface {
    async fn register(
        &self,
        args: HashMap<String, OwnedValue>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> HashMap<String, OwnedValue> {
        let Some(service) = dict_string(&args, "service") else {
            return RegisterReply::Failed("INTERNAL_ERROR").into_dbus_map();
        };
        let Some(token) = dict_string(&args, "token") else {
            return RegisterReply::Failed("INTERNAL_ERROR").into_dbus_map();
        };
        let description = dict_string(&args, "description").unwrap_or_default();
        let vapid = dict_string(&args, "vapid").filter(|v| !v.is_empty());

        let caller = resolve_caller(connection, &header).await;
        if !caller_may_register_service(connection, &caller, &service).await {
            return RegisterReply::Failed("UNAUTHORIZED").into_dbus_map();
        }

        let (tx, rx) = async_channel::bounded(1);
        let cmd = Command::Register {
            service,
            token,
            description,
            vapid,
            caller,
            reply: tx,
        };
        if self.commands.send(cmd).await.is_err() {
            return RegisterReply::Failed("INTERNAL_ERROR").into_dbus_map();
        }
        rx.recv()
            .await
            .unwrap_or(RegisterReply::Failed("INTERNAL_ERROR"))
            .into_dbus_map()
    }

    async fn unregister(
        &self,
        args: HashMap<String, OwnedValue>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> HashMap<String, OwnedValue> {
        let Some(token) = dict_string(&args, "token") else {
            return HashMap::new();
        };
        let caller = resolve_caller(connection, &header).await;
        let (tx, rx) = async_channel::bounded(1);
        let cmd = Command::Unregister {
            token,
            caller,
            reply: tx,
        };
        if self.commands.send(cmd).await.is_ok() {
            let _ = rx.recv().await;
        }
        HashMap::new()
    }
}

pub struct ManagementInterface {
    snapshot: Arc<Mutex<ManagementSnapshot>>,
    commands: Sender<Command>,
}

impl ManagementInterface {
    pub fn new(snapshot: Arc<Mutex<ManagementSnapshot>>, commands: Sender<Command>) -> Self {
        Self { snapshot, commands }
    }

    fn current(&self) -> ManagementSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

#[zbus::interface(name = "org.denialwm.Push1")]
impl ManagementInterface {
    #[zbus(property)]
    fn enabled(&self) -> bool {
        self.current().enabled
    }

    #[zbus(property)]
    fn backend(&self) -> String {
        self.current().backend
    }

    #[zbus(property)]
    fn server_url(&self) -> String {
        self.current().server_url
    }

    #[zbus(property)]
    fn has_auth_token(&self) -> bool {
        self.current().has_auth_token
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.current().connected
    }

    #[zbus(property)]
    fn status(&self) -> String {
        self.current().status
    }

    #[zbus(property)]
    fn last_error(&self) -> String {
        self.current().last_error
    }

    #[zbus(property)]
    fn registration_count(&self) -> u32 {
        self.current().registrations.len().min(u32::MAX as usize) as u32
    }

    #[zbus(property)]
    fn registrations(&self) -> Vec<HashMap<String, OwnedValue>> {
        self.current()
            .registrations
            .into_iter()
            .map(registration_to_dict)
            .collect()
    }

    async fn configure(&self, options: HashMap<String, OwnedValue>) -> fdo::Result<()> {
        let patch = parse_config_patch(&options).map_err(fdo::Error::InvalidArgs)?;
        let (tx, rx) = async_channel::bounded(1);
        self.commands
            .send(Command::Configure { patch, reply: tx })
            .await
            .map_err(|_| fdo::Error::Failed("daemon stopped".into()))?;
        rx.recv()
            .await
            .map_err(|_| fdo::Error::Failed("daemon did not reply".into()))?
            .map_err(fdo::Error::InvalidArgs)
    }

    async fn revoke(&self, token: String) -> fdo::Result<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.commands
            .send(Command::Revoke { token, reply: tx })
            .await
            .map_err(|_| fdo::Error::Failed("daemon stopped".into()))?;
        rx.recv()
            .await
            .map_err(|_| fdo::Error::Failed("daemon did not reply".into()))?
            .map_err(fdo::Error::InvalidArgs)
    }

    async fn reconnect(&self) -> fdo::Result<()> {
        self.commands
            .send(Command::Reconnect)
            .await
            .map_err(|_| fdo::Error::Failed("daemon stopped".into()))
    }
}

pub async fn publish_snapshot(
    connection: &Connection,
    slot: &Arc<Mutex<ManagementSnapshot>>,
    next: ManagementSnapshot,
) {
    let changed = {
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        if *guard == next {
            false
        } else {
            *guard = next;
            true
        }
    };
    if !changed {
        return;
    }
    let Ok(emitter) = SignalEmitter::new(connection, MANAGEMENT_PATH) else {
        return;
    };
    if let Ok(iface_ref) = connection
        .object_server()
        .interface::<_, ManagementInterface>(MANAGEMENT_PATH)
        .await
    {
        let iface = iface_ref.get().await;
        let _ = iface.enabled_changed(&emitter).await;
        let _ = iface.backend_changed(&emitter).await;
        let _ = iface.server_url_changed(&emitter).await;
        let _ = iface.has_auth_token_changed(&emitter).await;
        let _ = iface.connected_changed(&emitter).await;
        let _ = iface.status_changed(&emitter).await;
        let _ = iface.last_error_changed(&emitter).await;
        let _ = iface.registration_count_changed(&emitter).await;
        let _ = iface.registrations_changed(&emitter).await;
    }
}

fn registration_to_dict(reg: Registration) -> HashMap<String, OwnedValue> {
    let mut map = HashMap::with_capacity(7);
    let insert_str = |m: &mut HashMap<String, OwnedValue>, k: &str, v: String| {
        if let Ok(val) = OwnedValue::try_from(Value::from(v)) {
            m.insert(k.into(), val);
        }
    };
    insert_str(&mut map, "token", reg.token);
    insert_str(&mut map, "service", reg.service);
    insert_str(&mut map, "description", reg.description);
    insert_str(&mut map, "endpoint", reg.endpoint);
    if let Ok(val) = OwnedValue::try_from(Value::from(reg.created_at)) {
        map.insert("created_at".into(), val);
    }
    if let Ok(val) = OwnedValue::try_from(Value::from(reg.last_message_at)) {
        map.insert("last_message_at".into(), val);
    }
    if let Ok(val) = OwnedValue::try_from(Value::from(reg.message_count)) {
        map.insert("message_count".into(), val);
    }
    map
}

fn dict_string(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| String::try_from(v).ok())
}

fn dict_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    map.get(key)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| bool::try_from(v).ok())
}

pub fn parse_config_patch(options: &HashMap<String, OwnedValue>) -> Result<ConfigPatch, String> {
    let mut patch = ConfigPatch {
        enabled: dict_bool(options, "enabled"),
        server_url: dict_string(options, "server_url"),
        auth_token: dict_string(options, "auth_token"),
        clear_auth_token: dict_bool(options, "clear_auth_token").unwrap_or(false),
        backend: None,
    };
    if let Some(raw_backend) = dict_string(options, "backend") {
        let Some(kind) = BackendKind::parse(&raw_backend) else {
            return Err(format!(
                "unsupported backend '{raw_backend}' (expected 'autopush' or 'ntfy')"
            ));
        };
        patch.backend = Some(kind);
    }
    Ok(patch)
}

async fn resolve_caller(connection: &Connection, header: &Header<'_>) -> CallerInfo {
    let sender = header
        .sender()
        .map(|name| name.as_str().to_owned())
        .unwrap_or_default();
    let mut flatpak_app_id = None;
    if !sender.is_empty()
        && let Ok(dbus) = DBusProxy::new(connection).await
        && let Ok(bus_name) = zbus::names::BusName::try_from(sender.as_str())
        && let Ok(pid) = dbus.get_connection_unix_process_id(bus_name).await
    {
        flatpak_app_id = read_flatpak_app_id(pid);
    }
    CallerInfo {
        sender,
        flatpak_app_id,
    }
}

fn read_flatpak_app_id(pid: u32) -> Option<String> {
    let content = fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info")).ok()?;
    parse_flatpak_info_app_id(&content)
}

fn parse_flatpak_info_app_id(content: &str) -> Option<String> {
    let mut in_application = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_application = trimmed == "[Application]";
            continue;
        }
        if in_application && let Some(value) = trimmed.strip_prefix("name=") {
            let app_id = value.trim();
            if !app_id.is_empty() {
                return Some(app_id.to_owned());
            }
        }
    }
    None
}

async fn caller_may_register_service(
    connection: &Connection,
    caller: &CallerInfo,
    service: &str,
) -> bool {
    if let Some(app_id) = &caller.flatpak_app_id
        && !flatpak_owns_service(app_id, service)
    {
        return false;
    }
    if caller.sender.is_empty() {
        return true;
    }
    let Ok(dbus) = DBusProxy::new(connection).await else {
        return true;
    };
    let Ok(bus_name) = zbus::names::BusName::try_from(service) else {
        return false;
    };
    match dbus.get_name_owner(bus_name).await {
        Ok(owner) => owner.as_str() == caller.sender,
        // Service name not currently owned (for example, activatable helper service):
        // allowed for unsandboxed session callers or matching Flatpak app IDs.
        Err(_) => true,
    }
}

pub fn flatpak_owns_service(app_id: &str, service: &str) -> bool {
    service == app_id
        || service
            .strip_prefix(app_id)
            .is_some_and(|rest| rest.starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flatpak_app_id_and_checks_ownership() {
        let info = "[Application]\nname=im.fluffychat.FluffyChat\nruntime=org.freedesktop.Platform/aarch64/24.08\n";
        let app_id = parse_flatpak_info_app_id(info).unwrap();
        assert_eq!(app_id, "im.fluffychat.FluffyChat");
        assert!(flatpak_owns_service(&app_id, "im.fluffychat.FluffyChat"));
        assert!(flatpak_owns_service(
            &app_id,
            "im.fluffychat.FluffyChat.UnifiedPush"
        ));
        assert!(!flatpak_owns_service(
            &app_id,
            "im.fluffychat.FluffyChatEvil"
        ));
        assert!(!flatpak_owns_service(&app_id, "org.kde.neochat"));
    }

    #[test]
    fn parses_configure_patch() {
        let mut map = HashMap::new();
        map.insert(
            "enabled".into(),
            OwnedValue::try_from(Value::from(true)).unwrap(),
        );
        map.insert(
            "backend".into(),
            OwnedValue::try_from(Value::from("ntfy")).unwrap(),
        );
        map.insert(
            "server_url".into(),
            OwnedValue::try_from(Value::from("https://push.example.org")).unwrap(),
        );
        map.insert(
            "auth_token".into(),
            OwnedValue::try_from(Value::from("tk_123")).unwrap(),
        );
        let patch = parse_config_patch(&map).unwrap();
        assert_eq!(patch.enabled, Some(true));
        assert_eq!(patch.backend, Some(BackendKind::Ntfy));
        assert_eq!(
            patch.server_url.as_deref(),
            Some("https://push.example.org")
        );
        assert_eq!(patch.auth_token.as_deref(), Some("tk_123"));
        assert!(!patch.clear_auth_token);
    }
}
