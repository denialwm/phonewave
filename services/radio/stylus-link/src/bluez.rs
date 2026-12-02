//! The BlueZ calls stylus-link makes, over its D-Bus API.

use async_io::Timer;
use futures_lite::FutureExt;
use std::{collections::HashMap, future::Future, time::Duration};
use zbus::{
    Connection, Proxy,
    fdo::{ManagedObjects, ObjectManagerProxy},
    proxy::CacheProperties,
    zvariant::{OwnedValue, Value},
};

pub const SERVICE: &str = "org.bluez";
pub const DEVICE: &str = "org.bluez.Device1";
pub const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

pub type Result<T> = std::result::Result<T, zbus::Error>;

/// Fails with a timeout error when `f` takes longer than `limit`.
pub async fn within<T>(limit: Duration, f: impl Future<Output = Result<T>>) -> Result<T> {
    f.or(async {
        Timer::after(limit).await;
        Err(zbus::Error::Failure(format!(
            "no answer within {} s",
            limit.as_secs()
        )))
    })
    .await
}

/// The error name of a BlueZ error reply, such as `org.bluez.Error.InProgress`.
pub fn error_name(e: &zbus::Error) -> Option<String> {
    match e {
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        zbus::Error::FDO(fdo) => match fdo.as_ref() {
            zbus::fdo::Error::ZBus(inner) => error_name(inner),
            _ => None,
        },
        _ => None,
    }
}

async fn proxy<'a>(conn: &Connection, path: &'a str, interface: &'a str) -> Result<Proxy<'a>> {
    zbus::proxy::Builder::new(conn)
        .destination(SERVICE)?
        .path(path)?
        .interface(interface)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

pub async fn objects(conn: &Connection) -> Result<ManagedObjects> {
    let manager = ObjectManagerProxy::builder(conn)
        .destination(SERVICE)?
        .path("/")?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    Ok(manager.get_managed_objects().await?)
}

pub fn flag(props: &HashMap<String, OwnedValue>, name: &str) -> bool {
    props
        .get(name)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}

pub fn text<'a>(props: &'a HashMap<String, OwnedValue>, name: &str) -> Option<&'a str> {
    props.get(name).and_then(|v| <&str>::try_from(v).ok())
}

/// A byte array property, such as a characteristic's `Value`.
pub fn bytes(value: &OwnedValue) -> Option<Vec<u8>> {
    match &**value {
        Value::Array(a) => a.iter().map(|b| u8::try_from(b).ok()).collect(),
        _ => None,
    }
}

pub async fn connect(conn: &Connection, device: &str) -> Result<()> {
    let d = proxy(conn, device, DEVICE).await?;
    within(Duration::from_secs(20), d.call::<_, _, ()>("Connect", &())).await
}

pub async fn start_notify(conn: &Connection, characteristic: &str) -> Result<()> {
    let c = proxy(conn, characteristic, CHARACTERISTIC).await?;
    match within(
        Duration::from_secs(5),
        c.call::<_, _, ()>("StartNotify", &()),
    )
    .await
    {
        // already on for this client
        Err(e) if error_name(&e).as_deref() == Some("org.bluez.Error.InProgress") => Ok(()),
        r => r,
    }
}

/// Writes with response, as stock writes the timing block.
pub async fn write(conn: &Connection, characteristic: &str, data: &[u8]) -> Result<()> {
    let c = proxy(conn, characteristic, CHARACTERISTIC).await?;
    let options: HashMap<&str, Value> = [("type", Value::from("request"))].into();
    within(
        Duration::from_secs(5),
        c.call::<_, _, ()>("WriteValue", &(data, options)),
    )
    .await
}
