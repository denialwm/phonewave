//! GeoClue's Wi-Fi source, as the user chose it
//!
//! GeoClue's Wi-Fi source sends the IDs of the access points around the phone
//! to an online service, which answers with a position. dmail turns it off
//! in `/etc/geoclue/conf.d/90-dmail.conf`, and ships `91-dmail-wifi.conf`
//! there as a link to [`CONF`], which it writes from the saved setting: a
//! comment while off, the Positon service while on. GeoClue reads its
//! configuration only as it starts, so a change restarts it if it runs.
//! Until dmail first writes the file after a boot, the link dangles: GeoClue
//! logs that and reads on, so the Wi-Fi source stays off.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{fs, io};

use zbus::Connection;

/// What `91-dmail-wifi.conf` links to.
pub const CONF: &str = "/run/dmail/geoclue-wifi.conf";

/// Positon's Ichnaea service with the key GeoClue's own configuration
/// carries. Positon lets non-commercial distributions turn it on for their
/// users; Phonewave is one.
pub const POSITON_URL: &str =
    "https://api.positon.xyz/v1/geolocate?key=56aba903-ae67-4f26-919b-15288b44bda9";

/// The file's text for the setting.
pub fn contents(on: bool) -> String {
    if on {
        format!(
            "# Wi-Fi location is on (dmail's Location1.WifiLocation): GeoClue\n\
             # sends the access points it sees to Positon.\n\
             [wifi]\n\
             enable=true\n\
             url={POSITON_URL}\n\
             submit-data=false\n"
        )
    } else {
        "# Wi-Fi location is off (dmail's Location1.WifiLocation).\n".into()
    }
}

/// Writes the file for the setting, always whole, so a file left by an
/// older dmail gets the right mode too. True when GeoClue would now read
/// something else than before; a missing file reads as off.
pub fn write(path: &Path, on: bool) -> io::Result<bool> {
    let new = contents(on);
    let old = match fs::read_to_string(path) {
        Ok(old) => old,
        Err(e) if e.kind() == io::ErrorKind::NotFound => contents(false),
        Err(e) => return Err(e),
    };
    let tmp = path.with_extension("new");
    fs::write(&tmp, &new)?;
    // GeoClue runs as a user of its own; dmail's umask would hide the file.
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
    fs::rename(&tmp, path)?;
    Ok(old != new)
}

/// Restarts GeoClue if it runs, so it reads the file again. Its clients
/// lose location for the moment it takes; one that is not running starts
/// with the file anyway.
pub async fn restart(conn: &Connection) {
    let done = conn
        .call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "TryRestartUnit",
            &("geoclue.service", "replace"),
        )
        .await;
    if let Err(e) = done {
        eprintln!("dmail: restarting GeoClue: {e}");
    }
}

/// Writes the file for the setting and restarts GeoClue if that changed
/// what it reads.
pub async fn apply(conn: &Connection, on: bool) -> io::Result<()> {
    if write(Path::new(CONF), on)? {
        restart(conn).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_only_a_change() {
        let dir = std::env::temp_dir().join(format!("dmail-geoclue-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("geoclue-wifi.conf");
        // Missing reads as off: writing off changes nothing GeoClue reads.
        assert!(!write(&path, false).unwrap());
        assert!(path.exists());
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!write(&path, false).unwrap());
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert!(write(&path, true).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[wifi]\nenable=true\n"));
        assert!(text.contains(&format!("url={POSITON_URL}\n")));
        assert!(text.contains("submit-data=false\n"));
        assert!(!write(&path, true).unwrap());
        assert!(write(&path, false).unwrap());
        assert!(!fs::read_to_string(&path).unwrap().contains("[wifi]"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
