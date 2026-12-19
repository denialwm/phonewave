//! dmail: the modem service. See DESIGN.md. `dmail --trace-sit` logs the
//! first bytes of each frame to and from a Shannon modem. SIGHUP (systemctl
//! reload) opens the message store once the phone's PIN opened its key.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use async_executor::LocalExecutor;
use async_signal::{Signal, Signals};
use dmail::bus::{Bus, Command};
use dmail::config::{self, Device, Settings};
use dmail::daemon::Daemon;
use dmail::locked;
use dmail::sms::inbox::Inbox;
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
    // Taken from the start, so that a reload never ends dmail.
    let mut reloads = Signals::new([Signal::Hup]).map_err(|e| format!("signals: {e}"))?;
    let Some(device_file) = config::device_file() else {
        return wait(signals);
    };
    let device = Device::load(&device_file)?;
    eprintln!("dmail: device file {}", device_file.display());
    let state_dir = PathBuf::from(config::STATE_DIR);
    let store = if locked::is_locked() {
        eprintln!("dmail: the phone waits for the PIN: what comes in is sealed until then");
        Store::locked(Inbox::new(&state_dir)).map_err(|e| format!("message store: {e}"))?
    } else {
        // What came during a locked start that never saw the PIN: no app
        // listens yet, as for what the SIM kept.
        let (store, news) = locked::open(&state_dir, &[])?;
        if !news.is_empty() {
            eprintln!("dmail: {} news from while locked", news.len());
        }
        store
    };
    let store = Arc::new(Mutex::new(store));
    let settings = Settings::load(&state_dir);
    let (commands_tx, commands) = async_channel::unbounded();

    let ex = LocalExecutor::new();
    future::block_on(ex.run(async {
        let nmea = dmail::nmea::serve(&ex, commands_tx.clone());
        let unlocked = commands_tx.clone();
        let bus = Bus::serve(&ex, commands_tx, store.clone(), settings)
            .await
            .map_err(|e| format!("D-Bus: {e}"))?;
        eprintln!("dmail: on the system bus");
        {
            let (store, bus, state_dir) = (store.clone(), bus.clone(), state_dir.clone());
            ex.spawn(async move {
                while reloads.next().await.is_some() {
                    if locked::unlock(&store, &state_dir, &bus) {
                        let _ = unlocked.send(Command::Unlocked).await;
                    }
                }
            })
            .detach();
        }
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
