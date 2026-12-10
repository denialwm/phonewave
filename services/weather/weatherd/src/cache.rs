//! Disk cache for geocoded places, reverse-geocoded auto-location labels, and
//! the most recent reading so restarts do not blank the lock screen unnecessarily.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::open_meteo::ResolvedPlace;

const MAX_CACHED_PLACES: usize = 32;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConfigKey {
    pub mode: String,
    pub country: String,
    pub city: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedReading {
    pub key: ConfigKey,
    pub temperature_c: f64,
    pub condition: String,
    pub is_day: bool,
    pub location: String,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    pub reading: Option<CachedReading>,
    #[serde(default)]
    pub places: HashMap<String, ResolvedPlace>,
    #[serde(default)]
    pub reverse_names: HashMap<String, String>,
}

impl Cache {
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(self) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn place_key(country: &str, city: &str) -> String {
        format!(
            "{}:{}",
            country.trim().to_ascii_uppercase(),
            city.trim().to_ascii_lowercase()
        )
    }

    /// Quantizes coordinates to ~5 km cells so small GPS jitter hits cache.
    pub fn coord_key(latitude: f64, longitude: f64) -> String {
        let lat = (latitude * 20.0).round() as i64;
        let lon = (longitude * 20.0).round() as i64;
        format!("{lat}:{lon}")
    }

    pub fn remember_place(&mut self, country: &str, city: &str, place: ResolvedPlace) {
        if self.places.len() >= MAX_CACHED_PLACES {
            self.places.clear();
        }
        self.places.insert(Self::place_key(country, city), place);
    }

    pub fn remember_reverse(&mut self, latitude: f64, longitude: f64, name: String) {
        if self.reverse_names.len() >= MAX_CACHED_PLACES {
            self.reverse_names.clear();
        }
        self.reverse_names
            .insert(Self::coord_key(latitude, longitude), name);
    }
}

pub fn default_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("weatherd").join("cache.json"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".cache")
                .join("weatherd")
                .join("cache.json")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_cache_file() {
        let dir = std::env::temp_dir().join(format!("weatherd-cache-{}", std::process::id()));
        let path = dir.join("cache.json");
        let mut cache = Cache::default();
        cache.remember_place(
            "it",
            "Rome",
            ResolvedPlace {
                name: "Rome".into(),
                country_code: "IT".into(),
                latitude: 41.89,
                longitude: 12.51,
            },
        );
        cache.remember_reverse(41.891, 12.512, "Rome".into());
        cache.reading = Some(CachedReading {
            key: ConfigKey {
                mode: "manual".into(),
                country: "IT".into(),
                city: "Rome".into(),
            },
            temperature_c: 20.5,
            condition: "clear".into(),
            is_day: true,
            location: "Rome".into(),
            updated_at: 1_796_000_000,
        });
        cache.save(&path);

        let loaded = Cache::load(&path);
        assert_eq!(loaded.reading, cache.reading);
        assert!(loaded.places.contains_key(&Cache::place_key("IT", "rome")));
        assert_eq!(
            loaded
                .reverse_names
                .get(&Cache::coord_key(41.892, 12.513))
                .map(String::as_str),
            Some("Rome")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
