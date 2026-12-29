//! callaudio: puts the sound card on its "Voice Call" UCM verb while the
//! modem has a call, and back on its previous profile afterwards. The calls
//! come from dmail (`org.dmail.Voice1.Calls`, system bus); the card's
//! profile is PipeWire's, so callaudio runs in the user's session.

mod native;
mod ringback;
mod service;

use std::process::ExitCode;

use async_signal::{Signal, Signals};
use futures_lite::{StreamExt, future};
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::names::InterfaceName;
use zbus::object_server::InterfaceRef;
use zbus::proxy::CacheProperties;

use ringback::{AudioMode, Call, desired_mode};
use service::{CallAudio, VERB};

const NAME: &str = "org.callaudio";
const PATH: &str = "/org/callaudio";
const DMAIL: &str = "org.dmail";
const MODEM: &str = "org.dmail.Modem1";
const VOICE: &str = "org.dmail.Voice1";

async fn calls(properties: &PropertiesProxy<'_>) -> Vec<Call> {
    let voice = InterfaceName::from_static_str_unchecked(VOICE);
    match properties.get(voice, "Calls").await {
        Ok(value) => Vec::<Call>::try_from(value).unwrap_or_default(),
        // dmail is not running: no calls.
        Err(_) => Vec::new(),
    }
}

async fn early_media(properties: &PropertiesProxy<'_>) -> Option<Vec<u8>> {
    let voice = InterfaceName::from_static_str_unchecked(VOICE);
    let value = properties.get(voice, "EarlyMedia").await.ok()?;
    Vec::<u8>::try_from(value).ok()
}

async fn sim_mcc(properties: &PropertiesProxy<'_>) -> Option<u16> {
    let modem = InterfaceName::from_static_str_unchecked(MODEM);
    let value = properties.get(modem, "Mcc").await.ok()?;
    u16::try_from(value).ok().filter(|&mcc| mcc != 0)
}

async fn follow(audio: &InterfaceRef<CallAudio>, mode: AudioMode, mcc: Option<u16>) {
    let changed = audio.get_mut().await.follow(mode, mcc);
    if changed {
        let emitter = audio.signal_emitter();
        let audio = audio.get().await;
        let _ = audio.active_changed(emitter).await;
        let _ = audio.muted_changed(emitter).await;
    }
}

enum Event {
    Changed,
    Stop,
}

async fn run(card: native::Card) -> zbus::Result<()> {
    let session = zbus::connection::Builder::session()?
        .name(NAME)?
        .serve_at(PATH, CallAudio::new(card))?
        .build()
        .await?;
    let audio = session
        .object_server()
        .interface::<_, CallAudio>(PATH)
        .await?;

    let system = zbus::Connection::system().await?;
    let properties = PropertiesProxy::builder(&system)
        .destination(DMAIL)?
        .path("/org/dmail")?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let mut changes = properties.receive_properties_changed().await?;
    let mut owners = DBusProxy::new(&system)
        .await?
        .receive_name_owner_changed_with_args(&[(0, DMAIL)])
        .await?;
    let mut signals = Signals::new([Signal::Term, Signal::Int])?;

    loop {
        let current = calls(&properties).await;
        let inband = if current.is_empty() {
            None
        } else {
            early_media(&properties).await
        };
        let mode = desired_mode(&current, inband.as_deref());
        let mcc = if mode == AudioMode::LocalRingback {
            sim_mcc(&properties).await
        } else {
            None
        };
        follow(&audio, mode, mcc).await;
        let event = future::or(
            async {
                match changes.next().await {
                    Some(_) => Event::Changed,
                    None => Event::Stop,
                }
            },
            future::or(
                async {
                    match owners.next().await {
                        Some(_) => Event::Changed,
                        None => Event::Stop,
                    }
                },
                async {
                    signals.next().await;
                    Event::Stop
                },
            ),
        )
        .await;
        if let Event::Stop = event {
            break;
        }
    }
    follow(&audio, AudioMode::Idle, None).await;
    Ok(())
}

/// The first card with the verb; waits for one while there is none, since
/// the session can start before the audio DSP has brought the card up.
fn card() -> std::io::Result<native::Card> {
    let watch = native::CardWatch::new()?;
    let mut waiting = false;
    loop {
        match native::find_card(VERB) {
            Ok(card) => return Ok(card),
            Err(e) if !waiting => {
                eprintln!("waiting for a sound card with a \"{VERB}\" UCM verb: {e}");
                waiting = true;
            }
            Err(_) => {}
        }
        watch.wait()?;
    }
}

fn main() -> ExitCode {
    let card = match card() {
        Ok(card) => card,
        Err(e) => {
            eprintln!("callaudio: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "card {}: volume {:?}, mute {:?}",
        card.index, card.volume, card.mute
    );
    match async_io::block_on(run(card)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("callaudio: {e}");
            ExitCode::FAILURE
        }
    }
}
