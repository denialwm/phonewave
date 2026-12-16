//! dmail: the modem service. See DESIGN.md. `dmail --trace-sit` logs the
//! first bytes of each frame to and from a Shannon modem.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use async_executor::LocalExecutor;
use async_signal::{Signal, Signals};
use dmail::bus::Bus;
use dmail::config::{self, Device, Settings};
use dmail::daemon::Daemon;
use dmail::sms::store::Store;
use futures_lite::{StreamExt, future};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dmail: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--trace-sit") => {
            dmail::sit::port::TRACE.store(true, std::sync::atomic::Ordering::Relaxed)
        }
        Some(other) => {
            return Err(format!(
                "unknown argument {other}; usage: dmail [--trace-sit]"
            ));
        }
    }
    let signals = Signals::new([Signal::Term, Signal::Int]).map_err(|e| format!("signals: {e}"))?;
    let Some(device_file) = config::device_file() else {
        return wait(signals);
    };
    let device = Device::load(&device_file)?;
    eprintln!("dmail: device file {}", device_file.display());
    let state_dir = PathBuf::from(config::STATE_DIR);
    let store =
        Store::open(&state_dir.join("messages.db")).map_err(|e| format!("message store: {e}"))?;
    dmail::mms::sweep(&store, &dmail::mms::dir());
    let unsent = store
        .fail_unsent()
        .map_err(|e| format!("message store: {e}"))?;
    if !unsent.is_empty() {
        eprintln!(
            "dmail: {} messages were cut off while sending",
            unsent.len()
        );
    }
    let store = Arc::new(Mutex::new(store));
    let settings = Settings::load(&state_dir);
    let (commands_tx, commands) = async_channel::unbounded();

    let ex = LocalExecutor::new();
    future::block_on(ex.run(async {
        let nmea = dmail::nmea::serve(&ex, commands_tx.clone());
        let bus = Bus::serve(&ex, commands_tx, store.clone(), settings)
            .await
            .map_err(|e| format!("D-Bus: {e}"))?;
        eprintln!("dmail: on the system bus");
        // A GNSS receiver of its own takes the location commands.
        let commands = match dmail::bcm::find() {
            Some(path) => dmail::bcm::serve(&ex, path, &bus, &nmea, commands),
            None => commands,
        };
        if let Err(e) = dmail::geoclue::apply(bus.connection(), settings.wifi_location).await {
            eprintln!("dmail: {}: {e}", dmail::geoclue::CONF);
        }
        Daemon {
            ex: &ex,
            bus,
            device,
            store,
            state_dir,
            commands,
            signals,
            settings,
            location: BTreeSet::new(),
            nmea,
        }
        .run()
        .await
    }))
}

/// A phone whose modem is not set up has no device file. dmail stays off the
/// bus, so apps see no modem, and waits to be stopped.
fn wait(mut signals: Signals) -> Result<(), String> {
    eprintln!("dmail: no device file: this phone's modem is not set up");
    future::block_on(signals.next());
    Ok(())
}
