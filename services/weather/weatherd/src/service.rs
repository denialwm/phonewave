//! `org.denialwm.Weather1` D-Bus interface and background polling worker.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender};
use futures_lite::FutureExt;
use zbus::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use crate::cache::{Cache, CachedReading, ConfigKey};
use crate::geoclue;
use crate::open_meteo;

pub const SERVICE_NAME: &str = "org.denialwm.Weather";
pub const OBJECT_PATH: &str = "/org/denialwm/Weather";
pub const PROVIDER_NAME: &str = "Open-Meteo";

const POLL_INTERVAL: Duration = Duration::from_secs(30 * 60);
const CACHE_TTL_SECS: i64 = 6 * 60 * 60;
const MANUAL_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
const RETRY_STEPS: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    Off,
    Auto,
    Manual,
}

impl Mode {
    fn parse(value: &str) -> Self {
        match value {
            "auto" => Self::Auto,
            "manual" => Self::Manual,
            _ => Self::Off,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WeatherConfig {
    pub mode: Mode,
    pub country: String,
    pub city: String,
}

impl WeatherConfig {
    pub fn is_active(&self) -> bool {
        match self.mode {
            Mode::Off => false,
            Mode::Auto => true,
            Mode::Manual => !self.country.is_empty() && !self.city.is_empty(),
        }
    }

    fn key(&self) -> ConfigKey {
        ConfigKey {
            mode: self.mode.as_str().to_owned(),
            country: self.country.clone(),
            city: self.city.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub available: bool,
    pub temperature_c: f64,
    pub condition: String,
    pub is_day: bool,
    pub location: String,
    pub updated_at: i64,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl Snapshot {
    pub fn unavailable() -> Self {
        Self {
            available: false,
            temperature_c: f64::NAN,
            condition: "unknown".to_owned(),
            is_day: true,
            location: String::new(),
            updated_at: 0,
        }
    }

    fn same(&self, other: &Self) -> bool {
        let same_temp = (self.temperature_c.is_nan() && other.temperature_c.is_nan())
            || (self.temperature_c - other.temperature_c).abs() < 1e-6;
        self.available == other.available
            && same_temp
            && self.condition == other.condition
            && self.is_day == other.is_day
            && self.location == other.location
            && self.updated_at == other.updated_at
    }
}

pub enum Command {
    Configure(WeatherConfig),
    Refresh,
}

pub struct WeatherInterface {
    state: Arc<Mutex<Snapshot>>,
    commands: Sender<Command>,
}

impl WeatherInterface {
    pub fn new(state: Arc<Mutex<Snapshot>>, commands: Sender<Command>) -> Self {
        Self { state, commands }
    }

    fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[zbus::interface(name = "org.denialwm.Weather1")]
impl WeatherInterface {
    #[zbus(property)]
    fn available(&self) -> bool {
        self.snapshot().available
    }

    #[zbus(property)]
    fn temperature_c(&self) -> f64 {
        self.snapshot().temperature_c
    }

    #[zbus(property)]
    fn condition(&self) -> String {
        self.snapshot().condition
    }

    #[zbus(property)]
    fn is_day(&self) -> bool {
        self.snapshot().is_day
    }

    #[zbus(property)]
    fn location(&self) -> String {
        self.snapshot().location
    }

    #[zbus(property)]
    fn updated_at(&self) -> i64 {
        self.snapshot().updated_at
    }

    #[zbus(property)]
    fn provider_name(&self) -> String {
        PROVIDER_NAME.to_owned()
    }

    async fn configure(&self, options: HashMap<String, OwnedValue>) {
        let config = parse_config(&options);
        let _ = self.commands.send(Command::Configure(config)).await;
    }

    async fn refresh(&self) {
        let _ = self.commands.send(Command::Refresh).await;
    }
}

fn parse_config(options: &HashMap<String, OwnedValue>) -> WeatherConfig {
    let string_of = |key: &str| -> String {
        options
            .get(key)
            .and_then(|value| value.try_clone().ok())
            .and_then(|value| String::try_from(value).ok())
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };
    let mode = Mode::parse(&string_of("mode"));
    let country = string_of("country").to_ascii_uppercase();
    let city = string_of("city");
    WeatherConfig {
        mode,
        country,
        city,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

async fn run_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    rx.recv().await.expect("worker thread exited unexpectedly")
}

/// Runs the weather refresh loop until the command channel closes.
pub async fn run_worker(
    connection: Connection,
    state: Arc<Mutex<Snapshot>>,
    commands: Receiver<Command>,
    cache_path: Option<PathBuf>,
) {
    let mut cache = cache_path.as_deref().map(Cache::load).unwrap_or_default();
    let mut config = WeatherConfig::default();
    let mut failures: usize = 0;
    let mut next_poll: Option<Instant> = None;
    let mut last_fetch: Option<Instant> = None;

    loop {
        let trigger = match next_poll {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                async { commands.recv().await.ok().map(Some) }
                    .or(async {
                        async_io::Timer::after(wait).await;
                        Some(None)
                    })
                    .await
            }
            None => commands.recv().await.ok().map(Some),
        };

        let Some(event) = trigger else {
            return;
        };

        let should_fetch = match event {
            Some(Command::Configure(next)) => {
                if next == config {
                    continue;
                }
                config = next;
                failures = 0;
                if !config.is_active() {
                    next_poll = None;
                    publish(&connection, &state, Snapshot::unavailable()).await;
                    continue;
                }
                // Show a fresh cached reading for this exact configuration right
                // away while deciding whether to re-fetch.
                let now = unix_now();
                let mut cache_fresh = false;
                if let Some(reading) = &cache.reading
                    && reading.key == config.key()
                    && now.saturating_sub(reading.updated_at) < CACHE_TTL_SECS
                {
                    let snapshot = Snapshot {
                        available: true,
                        temperature_c: reading.temperature_c,
                        condition: reading.condition.clone(),
                        is_day: reading.is_day,
                        location: reading.location.clone(),
                        updated_at: reading.updated_at,
                    };
                    publish(&connection, &state, snapshot).await;
                    let age = now.saturating_sub(reading.updated_at);
                    if age < POLL_INTERVAL.as_secs() as i64 {
                        let remaining =
                            POLL_INTERVAL.saturating_sub(Duration::from_secs(age.max(0) as u64));
                        next_poll = Some(Instant::now() + remaining);
                        cache_fresh = true;
                    }
                } else {
                    publish(&connection, &state, Snapshot::unavailable()).await;
                }
                !cache_fresh
            }
            Some(Command::Refresh) => {
                if !config.is_active() {
                    continue;
                }
                if last_fetch.is_some_and(|when| when.elapsed() < MANUAL_REFRESH_COOLDOWN) {
                    continue;
                }
                true
            }
            None => config.is_active(),
        };

        if !should_fetch {
            continue;
        }

        last_fetch = Some(Instant::now());
        match fetch_for_config(&config, &mut cache).await {
            Ok(snapshot) => {
                failures = 0;
                cache.reading = Some(CachedReading {
                    key: config.key(),
                    temperature_c: snapshot.temperature_c,
                    condition: snapshot.condition.clone(),
                    is_day: snapshot.is_day,
                    location: snapshot.location.clone(),
                    updated_at: snapshot.updated_at,
                });
                if let Some(path) = &cache_path {
                    cache.save(path);
                }
                publish(&connection, &state, snapshot).await;
                next_poll = Some(Instant::now() + POLL_INTERVAL);
            }
            Err(error) => {
                eprintln!("weatherd: {error}");
                let delay = RETRY_STEPS[failures.min(RETRY_STEPS.len() - 1)];
                failures = failures.saturating_add(1);
                next_poll = Some(Instant::now() + delay);
                // Expire stale reading if it has aged past TTL.
                let now = unix_now();
                let expired = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .updated_at;
                if expired > 0 && now.saturating_sub(expired) >= CACHE_TTL_SECS {
                    publish(&connection, &state, Snapshot::unavailable()).await;
                }
            }
        }
    }
}

async fn fetch_for_config(config: &WeatherConfig, cache: &mut Cache) -> Result<Snapshot, String> {
    let (latitude, longitude, location) = match config.mode {
        Mode::Off => return Ok(Snapshot::unavailable()),
        Mode::Manual => {
            let key = Cache::place_key(&config.country, &config.city);
            let place = if let Some(cached) = cache.places.get(&key).cloned() {
                cached
            } else {
                let country = config.country.clone();
                let city = config.city.clone();
                let resolved = run_blocking(move || open_meteo::geocode(&country, &city)).await?;
                cache.remember_place(&config.country, &config.city, resolved.clone());
                resolved
            };
            (place.latitude, place.longitude, place.name)
        }
        Mode::Auto => {
            let position = geoclue::locate().await?;
            let coord_key = Cache::coord_key(position.latitude, position.longitude);
            let label = if let Some(cached) = cache.reverse_names.get(&coord_key).cloned() {
                cached
            } else {
                let lat = position.latitude;
                let lon = position.longitude;
                let resolved = run_blocking(move || open_meteo::reverse_place(lat, lon))
                    .await
                    .unwrap_or_else(|| position.description.clone());
                if !resolved.is_empty() {
                    cache.remember_reverse(position.latitude, position.longitude, resolved.clone());
                }
                resolved
            };
            (position.latitude, position.longitude, label)
        }
    };

    let current = run_blocking(move || open_meteo::fetch_current(latitude, longitude)).await?;
    Ok(Snapshot {
        available: true,
        temperature_c: current.temperature_c,
        condition: current.condition.to_owned(),
        is_day: current.is_day,
        location,
        updated_at: unix_now(),
    })
}

async fn publish(connection: &Connection, state: &Arc<Mutex<Snapshot>>, next: Snapshot) {
    let changed = {
        let mut guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.same(&next) {
            false
        } else {
            *guard = next;
            true
        }
    };
    if !changed {
        return;
    }
    let Ok(emitter) = SignalEmitter::new(connection, OBJECT_PATH) else {
        return;
    };
    if let Ok(iface_ref) = connection
        .object_server()
        .interface::<_, WeatherInterface>(OBJECT_PATH)
        .await
    {
        let iface = iface_ref.get().await;
        let _ = iface.available_changed(&emitter).await;
        let _ = iface.temperature_c_changed(&emitter).await;
        let _ = iface.condition_changed(&emitter).await;
        let _ = iface.is_day_changed(&emitter).await;
        let _ = iface.location_changed(&emitter).await;
        let _ = iface.updated_at_changed(&emitter).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn parses_configure_options() {
        let mut map = HashMap::new();
        map.insert(
            "mode".into(),
            OwnedValue::try_from(Value::from("manual")).unwrap(),
        );
        map.insert(
            "country".into(),
            OwnedValue::try_from(Value::from("it")).unwrap(),
        );
        map.insert(
            "city".into(),
            OwnedValue::try_from(Value::from(" Rome ")).unwrap(),
        );
        let config = parse_config(&map);
        assert_eq!(config.mode, Mode::Manual);
        assert_eq!(config.country, "IT");
        assert_eq!(config.city, "Rome");
        assert!(config.is_active());
    }

    #[test]
    fn manual_requires_both_country_and_city() {
        let no_city = WeatherConfig {
            mode: Mode::Manual,
            country: "IT".into(),
            city: String::new(),
        };
        assert!(!no_city.is_active());
        let auto = WeatherConfig {
            mode: Mode::Auto,
            country: String::new(),
            city: String::new(),
        };
        assert!(auto.is_active());
    }
}
