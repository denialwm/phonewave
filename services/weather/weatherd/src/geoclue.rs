//! One-shot city-level location lookup through `org.freedesktop.GeoClue2`.
//!
//! weatherd starts a GeoClue client only for the duration of a single fix, then
//! stops it immediately so GPS/Wi-Fi location never stays active between polls.

use std::time::Duration;

use futures_lite::{FutureExt, StreamExt};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, MatchRule, MessageStream};

const SERVICE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER_INTERFACE: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT_INTERFACE: &str = "org.freedesktop.GeoClue2.Client";
const LOCATION_INTERFACE: &str = "org.freedesktop.GeoClue2.Location";

/// Identified to Denial's GeoClue agent (`denial-portal`), which prompts the
/// user once before granting location access.
const DESKTOP_ID: &str = "org.denialwm.Weather";
/// GeoClue2 `GClueAccuracyLevel.CITY` (4): enough for weather without needing
/// continuous GPS lock.
const ACCURACY_CITY: u32 = 4;
const DISTANCE_THRESHOLD_METERS: u32 = 5_000;
const FIX_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    pub description: String,
}

/// Obtains one city-level position fix from GeoClue2.
pub async fn locate() -> Result<Position, String> {
    let bus = Connection::system()
        .await
        .map_err(|error| format!("system bus unavailable: {error}"))?;
    let client_path: OwnedObjectPath = bus
        .call_method(
            Some(SERVICE),
            MANAGER_PATH,
            Some(MANAGER_INTERFACE),
            "GetClient",
            &(),
        )
        .await
        .map_err(|error| format!("GeoClue2 GetClient failed: {error}"))?
        .body()
        .deserialize()
        .map_err(|error| format!("GeoClue2 GetClient reply invalid: {error}"))?;

    let client = zbus::Proxy::new(&bus, SERVICE, client_path.as_str(), CLIENT_INTERFACE)
        .await
        .map_err(|error| format!("GeoClue2 client proxy failed: {error}"))?;

    client
        .set_property("DesktopId", DESKTOP_ID)
        .await
        .map_err(|error| format!("setting DesktopId failed: {error}"))?;
    let _ = client
        .set_property("RequestedAccuracyLevel", ACCURACY_CITY)
        .await;
    let _ = client
        .set_property("DistanceThreshold", DISTANCE_THRESHOLD_METERS)
        .await;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SERVICE)
        .map_err(|error| error.to_string())?
        .path(client_path.as_str())
        .map_err(|error| error.to_string())?
        .interface(CLIENT_INTERFACE)
        .map_err(|error| error.to_string())?
        .member("LocationUpdated")
        .map_err(|error| error.to_string())?
        .build();
    let mut updates = MessageStream::for_match_rule(rule, &bus, Some(8))
        .await
        .map_err(|error| format!("subscribing to GeoClue2 updates failed: {error}"))?;

    client
        .call_method("Start", &())
        .await
        .map_err(|error| format!("GeoClue2 Start failed: {error}"))?;

    let result = wait_for_location(&bus, &client, &mut updates).await;
    let _ = client.call_method("Stop", &()).await;
    result
}

async fn wait_for_location(
    bus: &Connection,
    client: &zbus::Proxy<'_>,
    updates: &mut MessageStream,
) -> Result<Position, String> {
    if let Ok(path) = client.get_property::<OwnedObjectPath>("Location").await
        && path.as_str() != "/"
    {
        return read_location(bus, path.as_str()).await;
    }

    let path = async {
        while let Some(message) = updates.next().await {
            let Ok(message) = message else {
                continue;
            };
            if let Ok((_, new_path)) = message
                .body()
                .deserialize::<(OwnedObjectPath, OwnedObjectPath)>()
                && new_path.as_str() != "/"
            {
                return Ok(new_path);
            }
        }
        Err("GeoClue2 update stream ended".to_owned())
    }
    .or(async {
        async_io::Timer::after(FIX_TIMEOUT).await;
        Err("timed out waiting for GeoClue2 fix".to_owned())
    })
    .await?;

    read_location(bus, path.as_str()).await
}

async fn read_location(bus: &Connection, path: &str) -> Result<Position, String> {
    let location = zbus::Proxy::new(bus, SERVICE, path, LOCATION_INTERFACE)
        .await
        .map_err(|error| format!("GeoClue2 location proxy failed: {error}"))?;
    let latitude: f64 = location
        .get_property("Latitude")
        .await
        .map_err(|error| format!("reading Latitude failed: {error}"))?;
    let longitude: f64 = location
        .get_property("Longitude")
        .await
        .map_err(|error| format!("reading Longitude failed: {error}"))?;
    if !latitude.is_finite() || !longitude.is_finite() {
        return Err("GeoClue2 returned non-finite coordinates".to_owned());
    }
    let description: String = location
        .get_property("Description")
        .await
        .unwrap_or_default();
    Ok(Position {
        latitude,
        longitude,
        description: description.trim().to_owned(),
    })
}
