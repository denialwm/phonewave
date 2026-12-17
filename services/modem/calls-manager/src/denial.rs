//! What calls-manager reads from Denial's settings: the calls app and the
//! language.

use std::path::PathBuf;

use serde_json::Value;

const DEFAULT_CALLS_APP: &str = "org.denialwm.Calls";

/// Denial's settings document, read afresh: as the running session
/// publishes it, every default included (`$XDG_RUNTIME_DIR/denial/settings.json`),
/// else the user's own file, which holds only what they changed. Null when
/// there is none.
pub fn settings() -> Value {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    [runtime, config]
        .into_iter()
        .flatten()
        .find_map(|dir| read_json(&dir.join("denial/settings.json")))
        .unwrap_or(Value::Null)
}

fn read_json(path: &std::path::Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The calls app the user set, by its desktop entry's id: Denial's
/// `lockScreen.callsApp`, the one app Denial shows over the lock screen
/// while its call notification stands.
pub fn calls_app(settings: &Value) -> String {
    settings["lockScreen"]["callsApp"]
        .as_str()
        .filter(|app| !app.is_empty())
        .unwrap_or(DEFAULT_CALLS_APP)
        .to_owned()
}
