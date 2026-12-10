//! Open-Meteo forecast and geocoding client, with optional reverse geocoding
//! for GeoClue coordinates.

use std::time::Duration;

use serde::{Deserialize, Serialize};

const USER_AGENT: &str = "phonewave-weatherd/0.1 (https://github.com/denialwm/phonewave)";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const REVERSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPlace {
    pub name: String,
    pub country_code: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurrentWeather {
    pub temperature_c: f64,
    pub condition: &'static str,
    pub is_day: bool,
}

/// Maps a WMO weather interpretation code (as returned by Open-Meteo) into
/// `org.denialwm.Weather1`'s canonical condition vocabulary.
pub fn condition_from_wmo(code: u32) -> &'static str {
    match code {
        0 => "clear",
        1 | 2 => "partly-cloudy",
        3 => "cloudy",
        45 | 48 => "fog",
        51 | 53 | 55 | 56 | 57 => "drizzle",
        61 | 63 | 65 | 66 | 67 | 80 | 81 | 82 => "rain",
        71 | 73 | 75 | 77 | 85 | 86 => "snow",
        95 | 96 | 99 => "storm",
        _ => "unknown",
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// RFC 3986 percent-encoding for URL query values.
pub fn encode_query(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Resolves a city and ISO 3166-1 alpha-2 country code using Open-Meteo's
/// geocoding API.
pub fn geocode(country: &str, city: &str) -> Result<ResolvedPlace, String> {
    let city = city.trim();
    let country = country.trim().to_ascii_uppercase();
    if city.is_empty() || country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err("country and city are both required".to_owned());
    }
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=10&format=json&language=en&countryCode={}",
        encode_query(city),
        encode_query(&country),
    );
    let body = agent(HTTP_TIMEOUT)
        .get(&url)
        .call()
        .map_err(|error| format!("geocoding request failed: {error}"))?
        .into_body()
        .read_to_string()
        .map_err(|error| format!("reading geocoding response failed: {error}"))?;
    parse_geocode_response(&body, &country)
}

#[derive(Deserialize)]
struct GeocodeResponse {
    #[serde(default)]
    results: Vec<GeocodeEntry>,
}

#[derive(Deserialize)]
struct GeocodeEntry {
    name: String,
    #[serde(default)]
    country_code: String,
    latitude: f64,
    longitude: f64,
}

fn parse_geocode_response(body: &str, country: &str) -> Result<ResolvedPlace, String> {
    let response: GeocodeResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid geocoding response: {error}"))?;
    let entry = response
        .results
        .into_iter()
        .find(|entry| {
            entry.latitude.is_finite()
                && entry.longitude.is_finite()
                && (country.is_empty() || entry.country_code.eq_ignore_ascii_case(country))
        })
        .ok_or_else(|| format!("no matching city found in {country}"))?;
    Ok(ResolvedPlace {
        name: entry.name,
        country_code: entry.country_code.to_ascii_uppercase(),
        latitude: entry.latitude,
        longitude: entry.longitude,
    })
}

/// Fetches current weather at `(latitude, longitude)` from Open-Meteo.
pub fn fetch_current(latitude: f64, longitude: f64) -> Result<CurrentWeather, String> {
    if !latitude.is_finite() || !longitude.is_finite() {
        return Err("coordinates must be finite".to_owned());
    }
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={latitude:.4}&longitude={longitude:.4}&current=temperature_2m,weather_code,is_day&timezone=auto"
    );
    let body = agent(HTTP_TIMEOUT)
        .get(&url)
        .call()
        .map_err(|error| format!("forecast request failed: {error}"))?
        .into_body()
        .read_to_string()
        .map_err(|error| format!("reading forecast response failed: {error}"))?;
    parse_forecast_response(&body)
}

#[derive(Deserialize)]
struct ForecastResponse {
    current: ForecastCurrent,
}

#[derive(Deserialize)]
struct ForecastCurrent {
    temperature_2m: f64,
    weather_code: u32,
    is_day: u8,
}

fn parse_forecast_response(body: &str) -> Result<CurrentWeather, String> {
    let response: ForecastResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid forecast response: {error}"))?;
    let temperature_c = response.current.temperature_2m;
    if !temperature_c.is_finite() || !(-100.0..=100.0).contains(&temperature_c) {
        return Err(format!("temperature out of bounds: {temperature_c}"));
    }
    Ok(CurrentWeather {
        temperature_c,
        condition: condition_from_wmo(response.current.weather_code),
        is_day: response.current.is_day != 0,
    })
}

/// Best-effort reverse geocoding for automatic location mode. Returns `None` on
/// any failure so weather readings still succeed without a city label.
pub fn reverse_place(latitude: f64, longitude: f64) -> Option<String> {
    if !latitude.is_finite() || !longitude.is_finite() {
        return None;
    }
    let url = format!(
        "https://nominatim.openstreetmap.org/reverse?format=jsonv2&lat={latitude:.3}&lon={longitude:.3}&zoom=10&accept-language=en"
    );
    let body = agent(REVERSE_TIMEOUT)
        .get(&url)
        .call()
        .ok()?
        .into_body()
        .read_to_string()
        .ok()?;
    parse_reverse_response(&body)
}

#[derive(Deserialize)]
struct ReverseResponse {
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: ReverseAddress,
}

#[derive(Default, Deserialize)]
struct ReverseAddress {
    city: Option<String>,
    town: Option<String>,
    village: Option<String>,
    municipality: Option<String>,
    county: Option<String>,
}

fn parse_reverse_response(body: &str) -> Option<String> {
    let response: ReverseResponse = serde_json::from_str(body).ok()?;
    for candidate in [
        response.address.city,
        response.address.town,
        response.address.village,
        response.address.municipality,
        response.address.county,
        Some(response.name),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_wmo_codes() {
        assert_eq!(condition_from_wmo(0), "clear");
        assert_eq!(condition_from_wmo(1), "partly-cloudy");
        assert_eq!(condition_from_wmo(2), "partly-cloudy");
        assert_eq!(condition_from_wmo(3), "cloudy");
        assert_eq!(condition_from_wmo(45), "fog");
        assert_eq!(condition_from_wmo(53), "drizzle");
        assert_eq!(condition_from_wmo(61), "rain");
        assert_eq!(condition_from_wmo(80), "rain");
        assert_eq!(condition_from_wmo(73), "snow");
        assert_eq!(condition_from_wmo(95), "storm");
        assert_eq!(condition_from_wmo(999), "unknown");
    }

    #[test]
    fn encodes_query_values() {
        assert_eq!(encode_query("New York"), "New%20York");
        assert_eq!(encode_query("São Paulo"), "S%C3%A3o%20Paulo");
    }

    #[test]
    fn parses_geocode_filtering_by_country() {
        let body = r#"{
            "results": [
                {"name": "Rome", "country_code": "US", "latitude": 34.257, "longitude": -85.1647},
                {"name": "Rome", "country_code": "IT", "latitude": 41.8919, "longitude": 12.5113}
            ]
        }"#;
        let place = parse_geocode_response(body, "IT").unwrap();
        assert_eq!(place.name, "Rome");
        assert_eq!(place.country_code, "IT");
        assert!((place.latitude - 41.8919).abs() < 1e-4);
    }

    #[test]
    fn parses_forecast() {
        let body = r#"{
            "current": {
                "temperature_2m": 22.7,
                "weather_code": 2,
                "is_day": 1
            }
        }"#;
        let weather = parse_forecast_response(body).unwrap();
        assert_eq!(weather.temperature_c, 22.7);
        assert_eq!(weather.condition, "partly-cloudy");
        assert!(weather.is_day);
    }

    #[test]
    fn parses_reverse_place() {
        let body = r#"{"name": "Area", "address": {"city": "Milan"}}"#;
        assert_eq!(parse_reverse_response(body).as_deref(), Some("Milan"));
        let town = r#"{"name": "Fallback", "address": {"town": "Como"}}"#;
        assert_eq!(parse_reverse_response(town).as_deref(), Some("Como"));
    }
}
