//! `phonewave-pushd`: UnifiedPush v2 session D-Bus distributor for Phonewave.

use std::sync::{Arc, Mutex};

use async_signal::{Signal, Signals};
use futures_lite::{FutureExt, StreamExt};
use zbus::Connection;
use zbus::connection::Builder;

use phonewave_pushd::config::{self, Config};
use phonewave_pushd::connector::DbusConnector;
use phonewave_pushd::daemon::{Daemon, ManagementBus};
use phonewave_pushd::dbus_api::{
    DISTRIBUTOR_PATH, DISTRIBUTOR_SERVICE, DistributorInterface, MANAGEMENT_PATH,
    MANAGEMENT_SERVICE, ManagementInterface, ManagementSnapshot,
};
use phonewave_pushd::lifecycle;
use phonewave_pushd::state::{self, State};

fn main() {
    if let Err(error) = async_io::block_on(run()) {
        eprintln!("phonewave-pushd: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut signals = Signals::new([Signal::Term, Signal::Int])?;

    let config_path = config::default_path();
    let cfg = config_path.as_deref().map(Config::load).unwrap_or_default();
    let state_path = state::default_path();
    let st = state_path.as_deref().map(State::load).unwrap_or_default();

    let (cmd_tx, cmd_rx) = async_channel::bounded(64);
    let (life_tx, life_rx) = async_channel::bounded(32);

    let snapshot = Arc::new(Mutex::new(ManagementSnapshot::from_config(&cfg)));
    let dist_iface = DistributorInterface::new(cmd_tx.clone());
    let mgmt_iface = ManagementInterface::new(Arc::clone(&snapshot), cmd_tx);

    // Register both object paths before claiming bus names so D-Bus-activated callers never race.
    let connection = Builder::session()?
        .serve_at(DISTRIBUTOR_PATH, dist_iface)?
        .serve_at(MANAGEMENT_PATH, mgmt_iface)?
        .name(DISTRIBUTOR_SERVICE)?
        .name(MANAGEMENT_SERVICE)?
        .build()
        .await?;

    let system_bus = Connection::system().await.ok();
    let life_watcher = {
        let bus = system_bus.clone();
        let tx = life_tx.clone();
        async move {
            if let Some(bus) = bus {
                lifecycle::watch_system(bus, tx).await;
            } else {
                std::future::pending::<()>().await;
            }
        }
    };

    let daemon = Daemon::new(
        cfg,
        config_path,
        st,
        state_path,
        DbusConnector::new(connection.clone()),
        Some(ManagementBus {
            connection: connection.clone(),
            snapshot,
        }),
        system_bus,
    );

    let stop = async {
        let _ = signals.next().await;
    };

    daemon.run(cmd_rx, life_rx).or(life_watcher).or(stop).await;
    Ok(())
}
