//! Configuration storage for `phonewave-pushd`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::validation::{validate_autopush_url, validate_ntfy_url};

pub const DEFAULT_AUTOPUSH_URL: &str = "wss://push.services.mozilla.com/";
pub const DEFAULT_NTFY_URL: &str = "https://ntfy.sh";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    Autopush,
    Ntfy,
}

impl BackendKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "autopush" => Some(Self::Autopush),
            "ntfy" => Some(Self::Ntfy),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Autopush => "autopush",
            Self::Ntfy => "ntfy",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub backend: BackendKind,
    pub autopush_url: String,
    pub ntfy_url: String,
    pub ntfy_auth_token: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: BackendKind::Autopush,
            autopush_url: DEFAULT_AUTOPUSH_URL.to_owned(),
            ntfy_url: DEFAULT_NTFY_URL.to_owned(),
            ntfy_auth_token: None,
        }
    }
}

impl Config {
    /// Returns the URL of the currently selected backend.
    pub fn active_server_url(&self) -> &str {
        match self.backend {
            BackendKind::Autopush => &self.autopush_url,
            BackendKind::Ntfy => &self.ntfy_url,
        }
    }

    /// Returns whether an auth token is configured for the active backend.
    pub fn has_auth_token(&self) -> bool {
        match self.backend {
            BackendKind::Autopush => false,
            BackendKind::Ntfy => self
                .ntfy_auth_token
                .as_deref()
                .is_some_and(|t| !t.is_empty()),
        }
    }

    /// Validates and normalizes URLs in-place.
    pub fn validate(&mut self) -> Result<(), String> {
        self.autopush_url = validate_autopush_url(&self.autopush_url)?;
        self.ntfy_url = validate_ntfy_url(&self.ntfy_url)?;
        if let Some(token) = &self.ntfy_auth_token {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                self.ntfy_auth_token = None;
            } else if trimmed.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
                return Err("auth token must not contain newlines".into());
            } else {
                self.ntfy_auth_token = Some(trimmed.to_owned());
            }
        }
        Ok(())
    }

    /// Returns whether changing from `self` to `other` invalidates existing push endpoints.
    pub fn endpoints_changed(&self, other: &Self) -> bool {
        self.backend != other.backend || self.active_server_url() != other.active_server_url()
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut parsed: Self = match toml::from_str(&raw) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("phonewave-pushd: ignoring invalid config: {err}");
                return Self::default();
            }
        };
        if let Err(err) = parsed.validate() {
            eprintln!("phonewave-pushd: invalid URL in config, using defaults: {err}");
            return Self::default();
        }
        parsed
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let content = toml::to_string_pretty(self).map_err(io::Error::other)?;
        write_private_atomic(path, content.as_bytes())
    }
}

pub fn default_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(
            PathBuf::from(xdg)
                .join("phonewave-pushd")
                .join("config.toml"),
        );
    }
    let home = std::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("phonewave-pushd")
            .join("config.toml"),
    )
}

/// Atomically writes a private file (mode `0600` in a `0700` parent directory).
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let tmp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_config_with_private_permissions() {
        let dir =
            std::env::temp_dir().join(format!("phonewave-pushd-cfg-{}", uuid::Uuid::new_v4()));
        let path = dir.join("config.toml");
        let mut cfg = Config {
            enabled: true,
            backend: BackendKind::Ntfy,
            autopush_url: DEFAULT_AUTOPUSH_URL.into(),
            ntfy_url: "https://ntfy.example.org/".into(),
            ntfy_auth_token: Some("tk_secret123".into()),
        };
        cfg.validate().unwrap();
        assert_eq!(cfg.ntfy_url, "https://ntfy.example.org");
        cfg.save(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let loaded = Config::load(&path);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_endpoint_invalidation() {
        let a = Config::default();
        let mut b = a.clone();
        b.enabled = false;
        assert!(!a.endpoints_changed(&b));

        b.backend = BackendKind::Ntfy;
        assert!(a.endpoints_changed(&b));
    }
}
