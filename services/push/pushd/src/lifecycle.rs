//! System bus lifecycle watchers: logind `PrepareForSleep` and NetworkManager state.

use std::collections::HashMap;

use async_channel::Sender;
use futures_lite::{FutureExt, StreamExt};
use zbus::zvariant::{OwnedFd, OwnedValue};
use zbus::{Connection, MatchRule, MessageStream, proxy};

/// NetworkManager `NMState` values where general Internet/LAN routing is available.
const NM_STATE_CONNECTED_LOCAL: u32 = 50;
const NM_STATE_CONNECTED_SITE: u32 = 60;
const NM_STATE_CONNECTED_GLOBAL: u32 = 70;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecycleEvent {
    Suspending,
    Resumed,
    NetworkChanged { online: bool },
}

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait LoginManager {
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

/// Acquires a short-lived logind `delay` sleep inhibitor while delivering an incoming push.
///
/// Returns `None` if logind is unavailable (for example, inside containers or tests).
pub async fn acquire_delivery_sleep_lock(system_bus: Option<&Connection>) -> Option<OwnedFd> {
    let conn = system_bus?;
    let manager = LoginManagerProxy::new(conn).await.ok()?;
    manager
        .inhibit(
            "sleep",
            "phonewave-pushd",
            "Delivering incoming UnifiedPush notification",
            "delay",
        )
        .await
        .ok()
}

/// Watches logind sleep/resume and NetworkManager connectivity on the system bus.
pub async fn watch_system(system_bus: Connection, events: Sender<LifecycleEvent>) {
    let sleep_task = watch_sleep(system_bus.clone(), events.clone());
    let network_task = watch_network(system_bus, events);
    sleep_task.or(network_task).await;
}

async fn watch_sleep(conn: Connection, events: Sender<LifecycleEvent>) {
    let Ok(manager) = LoginManagerProxy::new(&conn).await else {
        std::future::pending::<()>().await;
        return;
    };
    let Ok(mut stream) = manager.receive_prepare_for_sleep().await else {
        std::future::pending::<()>().await;
        return;
    };
    while let Some(signal) = stream.next().await {
        let Ok(args) = signal.args() else {
            continue;
        };
        let ev = if args.start {
            LifecycleEvent::Suspending
        } else {
            LifecycleEvent::Resumed
        };
        if events.send(ev).await.is_err() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn watch_network(conn: Connection, events: Sender<LifecycleEvent>) {
    let Ok(state_rule) = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.NetworkManager")
        .and_then(|b| b.interface("org.freedesktop.NetworkManager"))
        .and_then(|b| b.member("StateChanged"))
        .map(|b| b.build())
    else {
        std::future::pending::<()>().await;
        return;
    };
    let Ok(props_rule) = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.NetworkManager")
        .and_then(|b| b.path("/org/freedesktop/NetworkManager"))
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .map(|b| b.build())
    else {
        std::future::pending::<()>().await;
        return;
    };

    let Ok(mut state_stream) = MessageStream::for_match_rule(state_rule, &conn, Some(16)).await
    else {
        std::future::pending::<()>().await;
        return;
    };
    let Ok(mut props_stream) = MessageStream::for_match_rule(props_rule, &conn, Some(16)).await
    else {
        std::future::pending::<()>().await;
        return;
    };

    let state_loop = async {
        while let Some(item) = state_stream.next().await {
            let Ok(msg) = item else {
                continue;
            };
            if let Ok(nm_state) = msg.body().deserialize::<u32>() {
                let online = nm_state_online(nm_state);
                if events
                    .send(LifecycleEvent::NetworkChanged { online })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        std::future::pending::<()>().await;
    };

    let props_loop = async {
        while let Some(item) = props_stream.next().await {
            let Ok(msg) = item else {
                continue;
            };
            let Ok((iface, changed, _invalidated)) =
                msg.body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
            else {
                continue;
            };
            if iface != "org.freedesktop.NetworkManager" {
                continue;
            }
            if changed.contains_key("PrimaryConnection") {
                // Switching between Wi-Fi and cellular (dmail) drops old NAT state;
                // nudge the daemon to verify or reconnect immediately.
                if events
                    .send(LifecycleEvent::NetworkChanged { online: true })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        std::future::pending::<()>().await;
    };

    state_loop.or(props_loop).await;
}

pub fn nm_state_online(state: u32) -> bool {
    matches!(
        state,
        NM_STATE_CONNECTED_LOCAL | NM_STATE_CONNECTED_SITE | NM_STATE_CONNECTED_GLOBAL
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_networkmanager_states() {
        assert!(!nm_state_online(10));
        assert!(!nm_state_online(20));
        assert!(!nm_state_online(40));
        assert!(nm_state_online(50));
        assert!(nm_state_online(60));
        assert!(nm_state_online(70));
    }
}
