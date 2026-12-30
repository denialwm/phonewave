//! The calls manager: what handles the modem's calls for whichever calls app
//! the user set, as Android's telephony does for the dialer. It follows
//! dmail's `Calls`:
//!
//! - While a call rings here it loops the ringtone the user chose (Denial's
//!   `sound.ringtone`), one of Denial's own or a file, at `sound.ringVolume`, and
//!   vibrates (`sound.vibrateForCalls`) with hapticd playing Android's default
//!   ring pattern, 1 s on and 1 s off. All of it follows the settings while it
//!   rings. A call waiting behind another does not ring or vibrate.
//! - It posts the call as a notification of the calls app: ringing, an
//!   incoming-call banner with Decline and Answer; then, while the call goes
//!   on, a quiet one with Hang up. Answer opens the calls app on the call.
//! - While the phone is locked, a call ringing starts the calls app. Denial
//!   shows the calls app's window over the lock screen while that app's call
//!   notification stands (`lockScreen.callsApp` in Denial's settings).
//!
//! Started with the graphical session by calls-manager.service.

mod bus;
mod contacts;
mod denial;
mod words;

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::pin::pin;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_io::{Async, Timer};
use futures_lite::{StreamExt, future};
use serde_json::Value as Json;
use tone_decoder::Tone;
use zbus::Connection;
use zbus::zvariant::{OwnedValue, Value};

use bus::{
    CallRow, Contacts1Proxy, Haptics1Proxy, NotificationsProxy, SessionProxy, Sims1Proxy,
    Voice1Proxy,
};
use denial::SettingsWatch;
use denial_sounds::player::{FOLLOW, Player, Role, Sound, restore};
use words::Words;

/// One beat of the ring: on, then off, in ms.
const ON: u32 = 1000;
const OFF: u32 = 1000;
/// Beats per request: hapticd plays at most 30 s at a time. The next request
/// goes out as one runs out.
const BEATS: u32 = 15;
/// A call is posted without waiting longer for the SIM's contacts, which
/// dmail is still reading right after the SIM opens.
const SIM_WAIT: Duration = Duration::from_millis(500);
/// A chosen ringtone that cannot start this long after it is opened leaves
/// the call to Denial's own.
const TONE_WAIT: Duration = Duration::from_millis(300);
/// Retry interval and cap when restoring the HiFi sink after a Voice Call ends.
const RESTORE_RETRY: Duration = Duration::from_millis(250);
const RESTORE_MAX_TRIES: u8 = 12;

enum Event {
    /// dmail's calls changed, or dmail came or went.
    Calls,
    Invoked(u32, String),
    Token(u32, String),
    /// The vibration asked for runs out.
    RunsOut,
    /// Denial's settings changed while a call rings.
    Settings,
    /// The ringtone follows the output.
    Follow,
    /// Retry restoring the output sink once `callaudio` returns to HiFi.
    RestoreSink,
    /// SIGTERM or SIGINT received: clean up and exit.
    Stop,
}

/// The notification posted for a call.
struct Posted {
    id: u32,
    /// dmail's id of the call.
    call: u8,
    /// What it says, to post again only when that changes.
    body: String,
}

/// An output that could not be put back yet.
struct PendingRestore {
    tries: u8,
    at: Instant,
}

fn main() -> ExitCode {
    match future::block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("calls-manager: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Captures SIGTERM and SIGINT on a non-blocking signalfd so an active ring
/// always restores the audio sink and cancels vibration on exit.
fn shutdown_signals() -> io::Result<Async<OwnedFd>> {
    // SAFETY: sigset_t is initialized via sigemptyset/sigaddset and passed to
    // pthread_sigmask and signalfd with valid pointers and flags.
    unsafe {
        let mut mask = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGTERM);
        libc::sigaddset(&mut mask, libc::SIGINT);
        if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Async::new(OwnedFd::from_raw_fd(fd))
    }
}

async fn run() -> zbus::Result<()> {
    let signals = match shutdown_signals() {
        Ok(signals) => Some(signals),
        Err(error) => {
            eprintln!("calls-manager: watching shutdown signals: {error}");
            None
        }
    };
    let system = Connection::system().await?;
    let voice = Voice1Proxy::new(&system).await?;
    let haptics = Haptics1Proxy::new(&system).await?;
    let session = Connection::session().await?;
    let notifications = NotificationsProxy::new(&session).await?;
    let graphical = match bus::graphical_session(&system).await {
        Ok(graphical) => Some(graphical),
        Err(error) => {
            eprintln!("calls-manager: finding the graphical session: {error}");
            None
        }
    };
    // Each change reads the calls afresh: dmail coming back has its own.
    let owners = voice
        .inner()
        .receive_owner_changed()
        .await?
        .map(|_| Event::Calls);
    let changes = voice.receive_calls_changed().await.map(|_| Event::Calls);
    let invoked = notifications
        .receive_action_invoked()
        .await?
        .filter_map(|signal| {
            let args = signal.args().ok()?;
            Some(Event::Invoked(*args.id(), args.action_key().clone()))
        });
    let tokens = notifications
        .receive_activation_token()
        .await?
        .filter_map(|signal| {
            let args = signal.args().ok()?;
            Some(Event::Token(*args.id(), args.activation_token().clone()))
        });
    let mut events = pin!(owners.or(changes).or(invoked).or(tokens));

    // Made for the first call that rings with it, and kept.
    let mut built_in = BuiltIn::default();
    // Active ringtone audio playback while a call rings.
    let mut ringer: Option<Player> = None;
    // If `callaudio` switched profiles before we put the output back,
    // restore it once all calls have ended.
    let mut pending_restore: Option<PendingRestore> = None;
    let mut calls_active = false;
    // Live watcher for the settings a ringing call follows.
    let mut watch: Option<SettingsWatch> = SettingsWatch::new().ok();
    // The vibration effect playing, and when it runs out.
    let mut playing: Option<(u64, Instant)> = None;
    let mut posted: Option<Posted> = None;
    // Denial sends an action's activation token just before the action.
    let mut token: Option<(u32, String)> = None;
    // The call ringing that was last seen.
    let mut rung: Option<u8> = None;
    let mut event = Event::Calls;

    loop {
        match event {
            Event::Calls => {
                let calls = voice.inner().get_property::<Vec<CallRow>>("Calls").await;
                let calls = calls.unwrap_or_default();
                calls_active = !calls.is_empty();
                let ringing = calls
                    .iter()
                    .find(|call| call.3 == "incoming")
                    .map(|call| call.0);
                if ringing.is_some() {
                    if watch.is_none() {
                        watch = SettingsWatch::new().ok();
                    }
                    let settings = denial::settings();
                    // Decoding goes on while hapticd is asked.
                    let chosen = chosen_tone(&settings, ringer.as_ref());
                    sync_vibration(&haptics, &mut playing, &settings).await;
                    sync_ringtone(
                        &mut ringer,
                        &mut built_in,
                        &mut pending_restore,
                        &settings,
                        chosen,
                    );
                } else {
                    stop_ringing(
                        &haptics,
                        &mut playing,
                        &mut ringer,
                        &mut pending_restore,
                        calls_active,
                    )
                    .await;
                    if !calls_active && let Some(again) = pending_restore.as_mut() {
                        again.at = Instant::now() + RESTORE_RETRY;
                    }
                }
                posted = post(&voice, &notifications, &calls, posted).await;
                if ringing.is_some() && ringing != rung && locked(graphical.as_ref()).await {
                    open(&denial::calls_app(&denial::settings()), None);
                }
                rung = ringing;
            }
            Event::Token(id, value) => token = Some((id, value)),
            Event::Invoked(id, action) => {
                if let Some(call) = posted.as_ref().filter(|p| p.id == id).map(|p| p.call) {
                    if matches!(action.as_str(), "answer" | "decline") {
                        // Stop ringing and restore the sink before answering so
                        // the HiFi volume is back before callaudio switches profiles.
                        stop_ringing(
                            &haptics,
                            &mut playing,
                            &mut ringer,
                            &mut pending_restore,
                            action == "answer",
                        )
                        .await;
                    }
                    let token = token.take().filter(|(of, _)| *of == id).map(|(_, t)| t);
                    act(&voice, call, &action, token).await;
                }
            }
            Event::RunsOut => {
                playing = None;
                sync_vibration(&haptics, &mut playing, &denial::settings()).await;
            }
            Event::Settings => {
                if rung.is_some() {
                    let settings = denial::settings();
                    let chosen = chosen_tone(&settings, ringer.as_ref());
                    sync_vibration(&haptics, &mut playing, &settings).await;
                    sync_ringtone(
                        &mut ringer,
                        &mut built_in,
                        &mut pending_restore,
                        &settings,
                        chosen,
                    );
                }
            }
            Event::Follow => {
                if let Some(active) = ringer.as_mut() {
                    active.set_volume(Role::Ringtone.volume(&denial::settings()));
                }
            }
            Event::RestoreSink => {
                if let Some(mut again) = pending_restore.take()
                    && !restore()
                {
                    again.tries = again.tries.saturating_add(1);
                    if again.tries < RESTORE_MAX_TRIES {
                        again.at = Instant::now() + RESTORE_RETRY;
                        pending_restore = Some(again);
                    }
                }
            }
            Event::Stop => {
                stop_ringing(
                    &haptics,
                    &mut playing,
                    &mut ringer,
                    &mut pending_restore,
                    false,
                )
                .await;
                if pending_restore.take().is_some() {
                    let _ = restore();
                }
                return Ok(());
            }
        }

        let next = async { events.next().await };
        let runs_out = async {
            match playing {
                Some((_, until)) => {
                    Timer::at(until).await;
                    Some(Event::RunsOut)
                }
                None => future::pending().await,
            }
        };
        let settings_changed = async {
            match (rung.is_some(), watch.as_mut()) {
                (true, Some(w)) => {
                    if w.changed().await.is_ok() {
                        Some(Event::Settings)
                    } else {
                        watch = None;
                        future::pending().await
                    }
                }
                _ => future::pending().await,
            }
        };
        let follow = async {
            if ringer.is_none() {
                return future::pending().await;
            }
            Timer::after(FOLLOW).await;
            Some(Event::Follow)
        };
        let restore_due = async {
            match (!calls_active, pending_restore.as_ref()) {
                (true, Some(again)) => {
                    Timer::at(again.at).await;
                    Some(Event::RestoreSink)
                }
                _ => future::pending().await,
            }
        };
        let stopped = async {
            match signals.as_ref() {
                Some(sig) => {
                    let _ = sig
                        .read_with(|fd| {
                            let mut info = [0u8; 128];
                            // SAFETY: reading signalfd_siginfo into a 128-byte buffer.
                            let n = unsafe {
                                libc::read(fd.as_raw_fd(), info.as_mut_ptr().cast(), info.len())
                            };
                            if n >= 0 {
                                Ok(())
                            } else {
                                Err(io::Error::last_os_error())
                            }
                        })
                        .await;
                    Some(Event::Stop)
                }
                None => future::pending().await,
            }
        };

        let timers = future::or(runs_out, future::or(follow, restore_due));
        let external = future::or(settings_changed, stopped);
        event = match future::or(next, future::or(timers, external)).await {
            Some(event) => event,
            None => {
                stop_ringing(
                    &haptics,
                    &mut playing,
                    &mut ringer,
                    &mut pending_restore,
                    false,
                )
                .await;
                return Ok(());
            }
        };
    }
}

/// A chosen file being decoded, and when it has to be ready.
struct Chosen {
    path: PathBuf,
    tone: Tone,
    deadline: Instant,
}

/// Opens the file a call is about to ring with. None while it rings already,
/// and for a tone that needs no file.
fn chosen_tone(settings: &Json, ringer: Option<&Player>) -> Option<Chosen> {
    if ringer.is_some() || Role::Ringtone.volume(settings) <= 0.0 {
        return None;
    }
    let denial::Ringtone::File(path) = denial::ringtone(settings) else {
        return None;
    };
    Some(Chosen {
        tone: Tone::open(&path),
        path,
        deadline: Instant::now() + TONE_WAIT,
    })
}

/// The last of Denial's own tones that rang, by name.
#[derive(Default)]
struct BuiltIn(Option<(String, Arc<[i16]>)>);

impl BuiltIn {
    /// The tone called `name`, or Denial's default when there is none.
    fn get(&mut self, name: &str) -> Arc<[i16]> {
        match &self.0 {
            Some((made, pcm)) if made == name => Arc::clone(pcm),
            _ => {
                let pcm: Arc<[i16]> = denial_sounds::make(name)
                    .or_else(|| denial_sounds::make(denial_sounds::RINGTONE))
                    .expect("Denial has its own ringtone")
                    .into();
                self.0 = Some((name.to_owned(), Arc::clone(&pcm)));
                pcm
            }
        }
    }
}

/// What `settings` say a call rings with. A chosen file that is not ready in
/// time leaves the call to Denial's own ringtone.
fn sound(settings: &Json, chosen: Option<Chosen>, built_in: &mut BuiltIn) -> Sound {
    if let Some(Chosen {
        path,
        tone,
        deadline,
    }) = chosen
    {
        match tone.ready(deadline) {
            Ok(rate) => return Sound::file(tone, rate),
            Err(error) => eprintln!("calls-manager: ringtone {}: {error}", path.display()),
        }
    }
    Sound::tone(match denial::ringtone(settings) {
        denial::Ringtone::Denial(name) => built_in.get(&name),
        _ => built_in.get(denial_sounds::RINGTONE),
    })
}

/// Starts, updates or stops the ringtone of a ringing call to match Denial's
/// `sound.ringtone` and `sound.ringVolume`. A call keeps the tone it began
/// with, unless that becomes silence.
fn sync_ringtone(
    ringer: &mut Option<Player>,
    built_in: &mut BuiltIn,
    pending_restore: &mut Option<PendingRestore>,
    settings: &Json,
    chosen: Option<Chosen>,
) {
    let volume = Role::Ringtone.volume(settings);
    if volume <= 0.0 || denial::ringtone(settings) == denial::Ringtone::Silent {
        if let Some(active) = ringer.take()
            && !active.stop()
        {
            *pending_restore = Some(PendingRestore {
                tries: 0,
                at: Instant::now() + RESTORE_RETRY,
            });
        }
        return;
    }
    if let Some(active) = ringer.as_mut() {
        active.set_volume(volume);
    } else {
        *ringer = Player::start(sound(settings, chosen, built_in), Role::Ringtone, volume)
            .inspect_err(|error| eprintln!("calls-manager: the ringtone: {error}"))
            .ok();
    }
}

/// Starts or stops the vibration of a ringing call to match Denial's
/// `sound.vibrateForCalls`.
async fn sync_vibration(
    haptics: &Haptics1Proxy<'_>,
    playing: &mut Option<(u64, Instant)>,
    settings: &Json,
) {
    match (denial::vibrate_for_calls(settings), playing.is_some()) {
        (true, false) => *playing = vibrate(haptics).await,
        (false, true) => stop_vibration(haptics, playing).await,
        _ => {}
    }
}

async fn stop_vibration(haptics: &Haptics1Proxy<'_>, playing: &mut Option<(u64, Instant)>) {
    if let Some((effect, _)) = playing.take()
        && let Err(error) = haptics.cancel(effect).await
    {
        eprintln!("calls-manager: stopping the vibration: {error}");
    }
}

async fn stop_ringing(
    haptics: &Haptics1Proxy<'_>,
    playing: &mut Option<(u64, Instant)>,
    ringer: &mut Option<Player>,
    pending_restore: &mut Option<PendingRestore>,
    call_continues: bool,
) {
    if let Some(active) = ringer.take()
        && !active.stop()
    {
        *pending_restore = Some(PendingRestore {
            tries: 0,
            at: Instant::now()
                + if call_continues {
                    Duration::from_secs(1)
                } else {
                    RESTORE_RETRY
                },
        });
    }
    stop_vibration(haptics, playing).await;
}

/// Asks hapticd for the next 30 s of the ring.
async fn vibrate(haptics: &Haptics1Proxy<'_>) -> Option<(u64, Instant)> {
    let steps: Vec<(u32, f64)> = (0..BEATS).flat_map(|_| [(ON, 1.0), (OFF, 0.0)]).collect();
    let length = Duration::from_millis(u64::from(BEATS * (ON + OFF)));
    match haptics.play_pattern("", &steps).await {
        Ok(effect) => Some((effect, Instant::now() + length)),
        Err(error) => {
            eprintln!("calls-manager: vibrating: {error}");
            None
        }
    }
}

/// Whom `number` reaches: the user's contacts first, then the SIM's.
async fn name_of(voice: &Voice1Proxy<'_>, number: &str) -> Option<String> {
    if number.is_empty() {
        return None;
    }
    if let Some(name) = contacts::name_of(number) {
        return Some(name);
    }
    let on_sim = async {
        let sim = Contacts1Proxy::new(voice.inner().connection()).await.ok()?;
        let (contacts, _) = sim.list().await.ok()?;
        contacts::on_sim(contacts, number)
    };
    let too_late = async {
        Timer::after(SIM_WAIT).await;
        None
    };
    future::or(on_sim, too_late).await
}

/// The slot of the SIM `call` is on, while two SIMs are used; None with one,
/// whose name says nothing.
async fn sim_of(voice: &Voice1Proxy<'_>, call: u8) -> Option<u8> {
    let sims = Sims1Proxy::new(voice.inner().connection()).await.ok()?;
    if !two_used(&sims.sims().await.ok()?) {
        return None;
    }
    let slots = voice.inner().get_property::<HashMap<u8, u8>>("CallSlots");
    slots.await.ok()?.get(&call).copied()
}

/// Whether two of dmail's SIMs can take calls.
fn two_used(sims: &[HashMap<String, OwnedValue>]) -> bool {
    let used = |sim: &&HashMap<String, OwnedValue>| {
        let state = sim
            .get("State")
            .and_then(|state| <&str>::try_from(state).ok());
        !matches!(state, None | Some("disabled" | "no-sim"))
    };
    sims.iter().filter(used).count() > 1
}

/// Shows the call that matters, in place of the last notification: one
/// ringing here first, else the one going on. Closes it once there is none.
async fn post(
    voice: &Voice1Proxy<'_>,
    notifications: &NotificationsProxy<'_>,
    calls: &[CallRow],
    posted: Option<Posted>,
) -> Option<Posted> {
    let shown = calls.iter().find(|call| call.3 == "incoming").or_else(|| {
        calls
            .iter()
            .find(|call| call.3 != "waiting" && call.3 != "ending")
    });
    let Some((call, number, _, state, _)) = shown else {
        if let Some(posted) = posted
            && let Err(error) = notifications.close_notification(posted.id).await
        {
            eprintln!("calls-manager: closing the call's notification: {error}");
        }
        return None;
    };
    // Read afresh each time: calls are rare, and the contacts, the language
    // and the calls app can change.
    let settings = denial::settings();
    let words = Words::new(&settings);
    let ringing = state == "incoming";
    let body = match state.as_str() {
        "incoming" => words.tr("Incoming call"),
        "dialing" | "alerting" => words.tr("Calling…"),
        "held" => words.tr("On hold"),
        _ => words.tr("Ongoing call"),
    };
    let body = match sim_of(voice, *call).await {
        Some(slot) => format!("{body} · {} {slot}", words.tr("SIM")),
        None => body.to_owned(),
    };
    let same = posted.as_ref().filter(|p| p.call == *call);
    if same.is_some_and(|p| p.body == body) {
        return posted;
    }
    let name = match name_of(voice, number).await {
        Some(name) => name,
        None if number.is_empty() => words.tr("Unknown caller").into(),
        None => number.clone(),
    };
    let app = denial::calls_app(&settings);
    let mut hints = HashMap::from([
        ("desktop-entry", Value::from(app.as_str())),
        ("x-denial-clearable", Value::from(false)),
    ]);
    let actions: &[&str] = if ringing {
        hints.insert("category", Value::from("call.incoming"));
        hints.insert("urgency", Value::from(2u8));
        // A new ring alerts; the same call again does not.
        hints.insert("x-denial-alert", Value::from(same.is_none()));
        &["decline", words.tr("Decline"), "answer", words.tr("Answer")]
    } else {
        hints.insert("category", Value::from("call"));
        hints.insert("resident", Value::from(true));
        hints.insert("x-denial-alert", Value::from(false));
        &["hangup", words.tr("Hang up")]
    };
    let replaces = posted.as_ref().map_or(0, |p| p.id);
    let name_of_app = desktop_entry(&app).map(|entry| entry.0).unwrap_or_default();
    match notifications
        .notify(&name_of_app, replaces, "", &name, &body, actions, hints, -1)
        .await
    {
        Ok(id) => Some(Posted {
            id,
            call: *call,
            body,
        }),
        Err(error) => {
            eprintln!("calls-manager: posting the call: {error}");
            posted
        }
    }
}

/// Runs a notification's action on call `call`.
async fn act(voice: &Voice1Proxy<'_>, call: u8, action: &str, token: Option<String>) {
    let done = match action {
        "answer" => {
            let done = voice.answer(call).await;
            if done.is_ok() {
                open(&denial::calls_app(&denial::settings()), token);
            }
            done
        }
        "decline" | "hangup" => voice.hangup(call).await,
        _ => return,
    };
    if let Err(error) = done {
        eprintln!("calls-manager: {action}: {error}");
    }
}

/// Whether Denial holds the session locked.
async fn locked(session: Option<&SessionProxy<'_>>) -> bool {
    let Some(session) = session else {
        return false;
    };
    session.locked_hint().await.unwrap_or_else(|error| {
        eprintln!("calls-manager: reading the lock: {error}");
        false
    })
}

/// Starts the app desktop entry `id` names, or raises it if it runs, with the
/// activation token.
fn open(id: &str, token: Option<String>) {
    let Some((_, exec)) = desktop_entry(id) else {
        return eprintln!("calls-manager: no desktop entry {id}");
    };
    let Some((program, args)) = exec.split_first() else {
        return;
    };
    let mut command = Command::new(program);
    command.args(args);
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    match command.spawn() {
        // Reaped on its own thread so it never lingers as a zombie.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(error) => eprintln!("calls-manager: {program}: {error}"),
    }
}

/// The name and the command of desktop entry `id`, from the first data
/// folder that has it. Field codes such as `%u` are left out.
fn desktop_entry(id: &str) -> Option<(String, Vec<String>)> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    let dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let text = home
        .into_iter()
        .chain(
            dirs.split(':')
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
        )
        .find_map(|dir| {
            std::fs::read_to_string(dir.join(format!("applications/{id}.desktop"))).ok()
        })?;
    let mut in_entry = false;
    let (mut name, mut exec) = (None, None);
    for line in text.lines() {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry && let Some(value) = line.strip_prefix("Name=") {
            name.get_or_insert_with(|| value.to_owned());
        } else if in_entry && let Some(value) = line.strip_prefix("Exec=") {
            exec.get_or_insert_with(|| {
                value
                    .split_whitespace()
                    .filter(|arg| !arg.starts_with('%'))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            });
        }
    }
    Some((name.unwrap_or_default(), exec?))
}

#[cfg(test)]
mod tests {
    use denial_sounds::player::Source;
    use serde_json::json;

    use super::*;

    fn chosen(settings: Json) -> Option<Chosen> {
        chosen_tone(&settings, None)
    }

    #[test]
    fn a_sim_is_named_only_beside_another_in_use() {
        let sim = |state: &'static str| {
            let state = OwnedValue::try_from(Value::from(state)).unwrap();
            HashMap::from([("State".to_owned(), state)])
        };
        assert!(two_used(&[sim("registered"), sim("searching")]));
        assert!(!two_used(&[sim("registered"), sim("disabled")]));
        assert!(!two_used(&[sim("no-sim"), sim("registered")]));
        assert!(!two_used(&[sim("registered")]));
        assert!(!two_used(&[]));
    }

    #[test]
    fn only_an_audible_file_is_opened() {
        assert!(chosen(json!({})).is_none());
        assert!(chosen(json!({"sound": {"ringtone": "none"}})).is_none());
        assert!(chosen(json!({"sound": {"ringtone": "/a.ogg", "ringVolume": 0}})).is_none());
        assert!(chosen(json!({"sound": {"ringtone": "/a.ogg", "silent": true}})).is_none());
        assert!(chosen(json!({"sound": {"ringtone": "/a.ogg"}})).is_some());
    }

    #[test]
    fn a_file_that_cannot_play_rings_with_the_built_in_tone_at_once() {
        for path in ["/nonexistent/gone.ogg", "/dev/zero", "/"] {
            let began = Instant::now();
            let mut built_in = BuiltIn(Some(("Denial".into(), Arc::new([7; 4]))));
            let settings = json!({"sound": {"ringtone": path}});
            let sound = sound(&settings, chosen(settings.clone()), &mut built_in);
            assert!(
                matches!(sound.source, Source::Tone(tone) if tone[..] == [7; 4]),
                "{path}"
            );
            assert!(began.elapsed() < TONE_WAIT * 2, "{path}");
        }
    }

    #[test]
    fn denials_own_tones_ring_by_name() {
        let mut built_in = BuiltIn::default();
        let mut ring = |tone: &str| {
            let settings = json!({"sound": {"ringtone": tone}});
            let sound = sound(&settings, chosen(settings.clone()), &mut built_in);
            match sound.source {
                Source::Tone(tone) => tone,
                _ => panic!("{tone} is no file"),
            }
        };
        let tide = ring("denial:Tide");
        assert_eq!(tide[..], denial_sounds::make("Tide").unwrap());
        // Made once.
        assert!(Arc::ptr_eq(&tide, &ring("denial:Tide")));
        let own = denial_sounds::make("Denial").unwrap();
        assert_eq!(ring("denial:A tone of the future")[..], own);
        assert_eq!(ring("")[..], own);
    }

    #[test]
    fn a_file_rings_at_its_own_rate() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../audio/tone-decoder/tests/tones/sine.ogg"
        );
        let settings = json!({"sound": {"ringtone": path}});
        let mut chosen = chosen(settings.clone()).unwrap();
        // A busy computer is not what this tests.
        chosen.deadline += Duration::from_secs(20);
        let sound = sound(&settings, Some(chosen), &mut BuiltIn::default());
        assert!(matches!(sound.source, Source::File(_)));
        assert_eq!(sound.rate, 44_100);
    }
}
