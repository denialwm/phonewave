//! IPv4 on an IPv6-only data session: the phone's 464XLAT CLAT
//! (`clat.service`, services/modem/clat). dmail starts it when a session
//! comes up with IPv6 only; the unit is bound to the cellular link, so it
//! stops by itself when the session ends and the link goes.

use zbus::Connection;

const UNIT: &str = "clat.service";

/// Starts the CLAT. A phone without it has no such unit: that is no error.
pub async fn start(conn: &Connection) {
    let done = conn
        .call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "StartUnit",
            &(UNIT, "replace"),
        )
        .await;
    match done {
        Ok(_) => eprintln!("dmail: IPv6-only session, started {UNIT}"),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" => {}
        Err(e) => eprintln!("dmail: starting {UNIT}: {e}"),
    }
}
