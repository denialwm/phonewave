//! Outbound calls to application connectors (`org.unifiedpush.Connector2`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use async_io::Timer;
use futures_lite::FutureExt;
use zbus::Connection;
use zbus::zvariant::Value;

pub const CONNECTOR_PATH: &str = "/org/unifiedpush/Connector";
pub const CONNECTOR_INTERFACE: &str = "org.unifiedpush.Connector2";

const CALL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryOutcome {
    Delivered,
    /// The connector bus name is not currently running and has no D-Bus activation file.
    ServiceUnavailable,
    /// Delivery failed transiently (timeout or remote error).
    Failed(String),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Abstraction over `org.unifiedpush.Connector2` delivery so tests can substitute a mock sink.
pub trait ConnectorSink {
    fn new_endpoint<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        endpoint: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome>;

    fn message<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        payload: &'a [u8],
        id: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome>;

    fn unregistered<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome>;
}

#[derive(Clone)]
pub struct DbusConnector {
    connection: Connection,
}

impl DbusConnector {
    pub fn new(connection: Connection) -> Self {
        Self { connection }
    }

    async fn call(
        &self,
        service: &str,
        method: &str,
        args: HashMap<&str, Value<'_>>,
    ) -> DeliveryOutcome {
        let fut = async {
            match self
                .connection
                .call_method(
                    Some(service),
                    CONNECTOR_PATH,
                    Some(CONNECTOR_INTERFACE),
                    method,
                    &(args,),
                )
                .await
            {
                Ok(_) => DeliveryOutcome::Delivered,
                Err(err) => classify_error(err),
            }
        };
        let timeout = async {
            Timer::after(CALL_TIMEOUT).await;
            DeliveryOutcome::Failed(format!(
                "timed out calling {service} {CONNECTOR_INTERFACE}.{method}"
            ))
        };
        fut.or(timeout).await
    }
}

fn classify_error(err: zbus::Error) -> DeliveryOutcome {
    if let zbus::Error::MethodError(name, _, _) = &err {
        let name = name.as_str();
        if name == "org.freedesktop.DBus.Error.ServiceUnknown"
            || name == "org.freedesktop.DBus.Error.NameHasNoOwner"
        {
            return DeliveryOutcome::ServiceUnavailable;
        }
    }
    DeliveryOutcome::Failed(err.to_string())
}

impl ConnectorSink for DbusConnector {
    fn new_endpoint<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        endpoint: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        Box::pin(async move {
            let mut args: HashMap<&str, Value<'_>> = HashMap::with_capacity(2);
            args.insert("token", Value::from(token));
            args.insert("endpoint", Value::from(endpoint));
            self.call(service, "NewEndpoint", args).await
        })
    }

    fn message<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
        payload: &'a [u8],
        id: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        Box::pin(async move {
            let mut args: HashMap<&str, Value<'_>> = HashMap::with_capacity(3);
            args.insert("token", Value::from(token));
            args.insert("message", Value::from(payload));
            if !id.is_empty() {
                args.insert("id", Value::from(id));
            }
            self.call(service, "Message", args).await
        })
    }

    fn unregistered<'a>(
        &'a self,
        service: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, DeliveryOutcome> {
        Box::pin(async move {
            let mut args: HashMap<&str, Value<'_>> = HashMap::with_capacity(1);
            args.insert("token", Value::from(token));
            self.call(service, "Unregistered", args).await
        })
    }
}
