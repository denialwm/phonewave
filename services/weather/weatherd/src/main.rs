//! `weatherd`: session D-Bus weather provider for Denial using Open-Meteo.

mod cache;
mod geoclue;
mod open_meteo;
mod service;

use std::sync::{Arc, Mutex};

use async_signal::{Signal, Signals};
use futures_lite::{FutureExt, StreamExt};
use zbus::connection::Builder;

use crate::service::{OBJECT_PATH, SERVICE_NAME, Snapshot, WeatherInterface};

fn main() {
    if let Err(error) = async_io::block_on(run()) {
        eprintln!("weatherd: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut signals = Signals::new([Signal::Term, Signal::Int])?;
    let state = Arc::new(Mutex::new(Snapshot::unavailable()));
    let (tx, rx) = async_channel::bounded(16);
    let iface = WeatherInterface::new(Arc::clone(&state), tx);

    let connection = Builder::session()?
        .name(SERVICE_NAME)?
        .serve_at(OBJECT_PATH, iface)?
        .build()
        .await?;

    let worker = service::run_worker(connection.clone(), state, rx, cache::default_path());
    let stop = async {
        let _ = signals.next().await;
    };
    worker.or(stop).await;
    Ok(())
}
