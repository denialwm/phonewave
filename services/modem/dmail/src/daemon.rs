//! The core: brings the modem up, follows it through its indications, holds
//! the data session and handles SMS. It runs on one thread; the D-Bus
//! interfaces reach it through `Command`s. See DESIGN.md, Boot.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use async_executor::{LocalExecutor, Task};
use async_io::Timer;
use async_signal::Signals;
use futures_lite::{StreamExt, future};

use crate::bus::{self, Bus, Command, Error, LocationProps, ModemProps, Reply, now};
use crate::clock::Moment;
use crate::config::{self, Device, Qmap, SIM_SLOTS, Settings};
use crate::ims::{self, Registration};
use crate::netlink::{self, Netlink, RouteWatch};
use crate::phonebook::{self, Phonebook};
use crate::place::{self, Place};
use crate::qmi::{self, Client, Message, service};
use crate::qrtr::{Addr, Event as QrtrEvent, Lookup, Service};
use crate::sim::{self, Pin};
use crate::sms::store::{Outgoing, Store};
use crate::sms::{pdu, wms};
use crate::subscription::{self, Subscription};
use crate::{apn, data, location, locked, modem, network, nmea, resolved, voice, xtra};

const SETUP: &str = "/usr/lib/dmail/modem-setup";
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);
const SERVICES_TIMEOUT: Duration = Duration::from_secs(30);
const NEEDED: [u32; 8] = [
    service::DMS,
    service::UIM,
    service::NAS,
    service::WDS,
    service::WMS,
    service::DPM,
    service::WDA,
    service::VOICE,
];
/// Right after its services appear the modem answers some requests with
/// "not ready" for a moment: dmail asks again this often, for this long.
const READY_POLL: Duration = Duration::from_millis(500);
const READY_WAIT: Duration = Duration::from_secs(20);
/// This many modem crashes within `CRASH_WINDOW` and dmail gives up.
const CRASH_LIMIT: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
/// Where the kernel lists remote processors.
const REMOTEPROC: &str = "/sys/class/remoteproc";
const LINK: &str = "rmnet_data0";
const MUX_ID: u8 = 1;
const ROUTE_METRIC: u32 = 10000;
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
/// How long a new main SIM looks for 4G and 5G alone. It attaches in 2 to 3 s
/// where there is any.
const FAST_WAIT: Duration = Duration::from_secs(10);
/// How long the radio stays off when it restarts.
const RADIO_OFF: Duration = Duration::from_secs(2);
/// The modem's message format for GSM/UMTS point-to-point SMS.
const FORMAT_GW_PP: u8 = 6;
/// Reject causes after which the modem stops asking for packet service until
/// the radio cycles: 3GPP TS 24.301, 7, 8 and 14.
const PS_REFUSED: [u8; 3] = [7, 8, 14];
/// dmail's one GNSS session id.
const GNSS_SESSION: u8 = 1;
/// After a failed XTRA download or injection, the next try waits this long.
const XTRA_RETRY: Duration = Duration::from_secs(600);
/// How long a GNSS engine looks for satellites by one place before it is told
/// another. With a good signal the right place brings a fix within 20 s.
const HINT_TIME: Duration = Duration::from_secs(90);

pub(crate) fn log(what: impl std::fmt::Display) {
    eprintln!("dmail: {what}");
}

fn qmi_error(what: &str) -> impl FnOnce(qmi::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

pub struct Daemon<'a> {
    pub ex: &'a LocalExecutor<'static>,
    pub bus: Bus,
    pub device: Device,
    pub store: Arc<Mutex<Store>>,
    pub state_dir: PathBuf,
    pub commands: Receiver<Command>,
    pub signals: Signals,
    pub settings: Settings,
    /// The bus names that want location, and NMEA readers as `nmea:N`.
    pub location: BTreeSet<String>,
    pub nmea: nmea::Feed,
}

enum Event {
    Uim(Message),
    Nas(Subscription, Message),
    Wds(Message),
    Wms(Subscription, Message),
    Voice(Subscription, Message),
    Gnss(Message),
    /// The modem registered its GNSS engine after dmail looked for it.
    GnssUp(Addr),
    Ims(Registration),
    /// The IPv4 routing table changed.
    Routes,
    Command(Command),
    ModemGone,
    Retry,
    /// `Life::fast_until` came.
    FastEnded,
    Stop,
}

/// How one life of the modem ended.
pub(crate) enum End {
    Stop,
    ModemGone,
    /// Asked to start over.
    Restart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sim {
    Missing,
    Locked,
    Ready,
}

impl Daemon<'_> {
    /// Brings the modem up and follows it. A failure leaves State `failed`
    /// until the modem's services register anew, then dmail starts over.
    pub async fn run(mut self) -> Result<(), String> {
        if self.device.at.is_some() {
            return crate::at_daemon::run(self).await;
        }
        let mut crashes = VecDeque::new();
        loop {
            let reason = match self.life().await {
                Ok(End::Stop) => return Ok(()),
                Ok(End::Restart) => {
                    log("starting the modem over, as asked");
                    crashes.clear();
                    continue;
                }
                Ok(End::ModemGone) => {
                    log("the modem went away");
                    let now = Instant::now();
                    crashes.push_back(now);
                    crashes.retain(|&t| now.duration_since(t) < CRASH_WINDOW);
                    if crashes.len() < CRASH_LIMIT {
                        continue;
                    }
                    format!("the modem went away {CRASH_LIMIT} times in 10 minutes")
                }
                Err(e) => e,
            };
            log(format!("failed: {reason}"));
            let props = ModemProps {
                state: "failed".into(),
                last_reject: self.bus.last_reject(),
                ..ModemProps::starting(self.settings.sim_slot)
            };
            self.publish_modem(&props);
            self.publish_data("failed");
            self.bus
                .update_location(|p| *p = LocationProps::with_state("unavailable"));
            if !self.idle().await {
                return Ok(());
            }
            crashes.clear();
        }
    }

    /// After a failure: answers what it can until the modem's services
    /// register anew (true) or dmail is told to stop (false).
    async fn idle(&mut self) -> bool {
        enum Idle {
            Command(Command),
            Restarted,
            Stop,
        }
        let sit_port = self.device.sit.as_ref().map(|s| s.port.clone());
        let mut restarted = pin!(async move {
            match sit_port {
                Some(port) => crate::sit::life::port_appeared(&port).await,
                None => modem_restarted().await,
            }
        });
        loop {
            let commands = &self.commands;
            let signals = &mut self.signals;
            let next = future::or(
                future::or(
                    async { commands.recv().await.map_or(Idle::Stop, Idle::Command) },
                    async {
                        signals.next().await;
                        Idle::Stop
                    },
                ),
                async {
                    restarted.as_mut().await;
                    Idle::Restarted
                },
            );
            let command = match next.await {
                Idle::Command(command) => command,
                Idle::Restarted => {
                    log("the modem's services registered again: starting over");
                    return true;
                }
                Idle::Stop => return false,
            };
            match command {
                Command::SetData(enabled, reply) => {
                    self.settings.data_enabled = enabled;
                    self.save(config::DATA_ENABLED, enabled.into());
                    let _ = reply.try_send(Ok(()));
                    self.publish_data(if enabled { "failed" } else { "off" });
                }
                Command::SetRadioPower(powered, reply) => {
                    self.settings.radio_enabled = powered;
                    self.save(config::RADIO_ENABLED, powered.into());
                    let _ = reply.try_send(Ok(()));
                    let props = ModemProps {
                        state: if powered { "failed" } else { "off" }.into(),
                        radio_powered: powered,
                        ..ModemProps::starting(self.settings.sim_slot)
                    };
                    self.publish_modem(&props);
                }
                Command::Restart(reply) => {
                    let _ = reply.try_send(Ok(()));
                    log("starting the modem over, as asked");
                    return true;
                }
                Command::UnlockPin(_, _, reply)
                | Command::SetSimSlot(_, reply)
                | Command::SetSimEnabled(_, _, reply)
                | Command::Reconnect(reply)
                | Command::RestartRadio(reply)
                | Command::SetPreferredMode(_, reply) => {
                    let _ = reply.try_send(Err(Error::NotReady("the modem failed".into())));
                }
                Command::SetCallSlot(slot, reply) => self.set_call_slot(slot, reply),
                Command::SetMessageSlot(slot, reply) => self.set_message_slot(slot, reply),
                Command::SetDeliveryReports(enabled, reply) => {
                    self.set_delivery_reports(enabled, reply).await;
                }
                Command::Send(id) => fail_send(&self.bus, &self.store, id).await,
                Command::Dial(_, _, reply) => {
                    let _ = reply.try_send(Err(Error::NotReady("the modem failed".into())));
                }
                Command::Answer(_, reply)
                | Command::Hangup(_, reply)
                | Command::SendDtmf(_, _, reply)
                | Command::Hold(_, _, reply)
                | Command::LocationStart(_, reply) => {
                    let _ = reply.try_send(Err(Error::NotReady("the modem failed".into())));
                }
                Command::LocationStop(name, reply) => {
                    self.location.remove(&name);
                    let _ = reply.try_send(Ok(()));
                }
                Command::Contacts(request) => request.refuse_closed(),
                Command::NameLost(name) => {
                    self.location.remove(&name);
                }
                Command::Unlocked => {}
            }
        }
    }

    pub(crate) fn save(&self, name: &str, value: u8) {
        if let Err(e) = config::save(&self.state_dir, name, value) {
            log(format!("saving {name}: {e}"));
        }
    }

    fn set_sim_slot(&mut self, slot: u8) {
        self.settings.sim_slot = slot;
        self.save(config::SIM_SLOT, slot);
    }

    /// The SIM in `slot` is not used; 0 for none.
    fn set_sim_off(&mut self, slot: u8) {
        self.settings.sim_off = slot;
        self.save(config::SIM_OFF, slot);
    }

    pub(crate) fn set_call_slot(&mut self, slot: u8, reply: Reply) {
        self.settings.call_slot = slot;
        self.save(config::CALL_SLOT, slot);
        self.publish_slots();
        let _ = reply.try_send(Ok(()));
    }

    pub(crate) fn set_message_slot(&mut self, slot: u8, reply: Reply) {
        self.settings.message_slot = slot;
        self.save(config::MESSAGE_SLOT, slot);
        self.publish_slots();
        let _ = reply.try_send(Ok(()));
    }

    fn publish_slots(&self) {
        self.bus
            .publish_slots(self.settings.call_slot, self.settings.message_slot);
    }

    pub(crate) async fn set_delivery_reports(&mut self, enabled: bool, reply: Reply) {
        self.settings.delivery_reports = enabled;
        self.save(config::DELIVERY_REPORTS, enabled.into());
        let _ = reply.try_send(Ok(()));
        self.bus.publish_delivery_reports(enabled);
    }

    /// Publishes Data1's state, with the switch; any state but `connected`
    /// clears the session's details. Off and failed wait for no retry.
    pub(crate) fn publish_data(&self, state: &str) {
        self.update_data(|p| {
            p.state = state.into();
            if state != "connected" {
                p.end_session();
            }
            if state == "off" || state == "failed" {
                p.retry_at = Moment::NEVER;
            }
        });
    }

    pub(crate) fn update_data(&self, change: impl FnOnce(&mut bus::DataProps)) {
        let enabled = self.settings.data_enabled;
        self.bus.update_data(|p| {
            p.enabled = enabled;
            change(p);
        });
    }

    pub(crate) fn publish_modem(&self, props: &ModemProps) {
        self.bus.publish_modem(props);
    }

    /// One life of the modem, from bringing it up to it going away or dmail
    /// stopping.
    async fn life(&mut self) -> Result<End, String> {
        match self.device.sit.clone() {
            Some(sit) => self.life_sit(sit).await,
            None => self.life_qmi().await,
        }
    }

    /// One life of a QMI modem.
    async fn life_qmi(&mut self) -> Result<End, String> {
        self.bus.publish_other_sim(None);
        let props = ModemProps {
            last_reject: self.bus.last_reject(),
            radio_powered: self.settings.radio_enabled,
            state: if self.settings.radio_enabled {
                "starting"
            } else {
                "off"
            }
            .into(),
            ..ModemProps::starting(self.settings.sim_slot)
        };
        self.publish_modem(&props);
        run_setup().await?;
        let (lookup, found) = wait_services().await?;
        let client = |id: u32| -> Result<Rc<Client>, String> {
            Client::new(found[&id])
                .map(Rc::new)
                .map_err(|e| format!("QMI client: {e}"))
        };
        let m = Modem {
            dms: client(service::DMS)?,
            uim: client(service::UIM)?,
            wds: client(service::WDS)?,
            dpm: client(service::DPM)?,
            wda: client(service::WDA)?,
            services: found.clone(),
        };
        let mut main = Line {
            sub: Subscription::First,
            uim: m.uim.clone(),
            dms: m.dms.clone(),
            nas: client(service::NAS)?,
            wms: client(service::WMS)?,
            voice: client(service::VOICE)?,
            sim: Sim::Missing,
            props,
            mcc: None,
            phonebook: None,
            _tasks: Vec::new(),
        };
        // Watched from here on: the modem can go away while it comes up.
        let (tx, rx) = async_channel::unbounded();
        let watch = watch_services(self.ex, lookup, found, tx.clone());
        let crash = watch_crash(self.ex, tx.clone());
        let gone = async {
            let _ = rx.recv().await;
            Ok(None)
        };
        let radio_enabled = self.settings.radio_enabled;
        let preferred_mode = network::PreferredMode::from_code(self.settings.preferred_mode);
        let up = async {
            when_ready(|| configure(&m, &main, radio_enabled, preferred_mode))
                .await
                .map(Some)
                .map_err(|(step, e)| format!("{step}: {e}"))
        };
        let Some(has_nr) = future::or(up, gone).await? else {
            return Ok(End::ModemGone);
        };
        if has_nr {
            main.props.preferred_mode = preferred_mode.as_str().into();
        }

        main.follow(self.ex, &tx);
        let mut tasks = vec![
            forward(self.ex, m.uim.clone(), Event::Uim, tx.clone()),
            forward(self.ex, m.wds.clone(), Event::Wds, tx.clone()),
            watch,
            crash,
        ];
        let ims_tx = tx.clone();
        let events = tx.clone();
        match RouteWatch::new() {
            Ok(routes) => tasks.push(watch_routes(self.ex, routes, tx)),
            Err(e) => log(format!("following routes: {e}")),
        }
        // A modem that runs one subscription refuses the question.
        let asked = when_ready(|| async {
            let standby = subscription::dual_standby(&main.nas).await;
            standby.map_err(|e| ("dual standby", e))
        });
        let dual = match asked.await {
            Ok(_) => true,
            Err((_, e)) => {
                log(format!("one SIM at a time: {e}"));
                false
            }
        };
        let mut life = Life {
            m,
            main,
            second: None,
            dual,
            rearrange: false,
            netlink: Netlink::new().map_err(|e| format!("rtnetlink: {e}"))?,
            endpoint: self.device.endpoint()?,
            qmap: self.device.data.qmap().ok_or("qmap is \"v4\" or \"v5\"")?,
            attached: false,
            port_ready: false,
            apn: None,
            session: None,
            retry: FIRST_RETRY,
            retry_at: None,
            fast_until: None,
            refused: false,
            dns: Vec::new(),
            dns_default: None,
            family: data::IPV4,
            calls: Vec::new(),
            ims: Registration::Off,
            gnss: None,
            events,
            _tasks: tasks,
        };
        life.find_gnss(self).await;

        // A SIM that cannot be opened yet is tried again on its next status
        // indication.
        let second = match life.open_main(self).await {
            Ok(second) => second,
            Err(e) => {
                log(e);
                None
            }
        };
        life.start_main(self).await;
        if let Some(task) = life.start_ims(self, ims_tx).await {
            life._tasks.push(task);
        }
        // Calls already running when dmail started.
        life.read_calls(self, Subscription::First).await;
        life.run_second(self, second).await;

        let end = loop {
            let commands = &self.commands;
            let signals = &mut self.signals;
            let (retry_at, fast_until) = (life.retry_at, life.fast_until);
            let event = future::or(
                future::or(
                    async { rx.recv().await.unwrap_or(Event::ModemGone) },
                    async { commands.recv().await.map_or(Event::Stop, Event::Command) },
                ),
                future::or(
                    async {
                        signals.next().await;
                        Event::Stop
                    },
                    future::or(at(retry_at, Event::Retry), at(fast_until, Event::FastEnded)),
                ),
            );
            match event.await {
                Event::Uim(msg) => life.on_uim(self, msg).await,
                Event::Nas(sub, msg) => life.on_nas(self, sub, msg).await,
                Event::Wds(msg) => life.on_wds(self, msg).await,
                Event::Wms(sub, msg) => life.on_wms(self, sub, msg).await,
                Event::Voice(sub, msg) => life.on_voice(self, sub, msg).await,
                Event::Gnss(msg) => life.on_gnss(self, msg).await,
                Event::GnssUp(addr) => life.gnss_up(self, addr).await,
                Event::Ims(r) => life.on_ims(self, r).await,
                Event::Routes => life.follow_routes(self).await,
                Event::Command(Command::Restart(reply)) => {
                    if !life.calls.is_empty() {
                        let _ = reply.try_send(Err(Error::NotReady("a call is on".into())));
                        continue;
                    }
                    let _ = reply.try_send(Ok(()));
                    break End::Restart;
                }
                Event::Command(c) => life.on_command(self, c).await,
                Event::Retry => {
                    life.retry_at = None;
                    life.connect(self).await;
                }
                Event::FastEnded => {
                    life.fast_until = None;
                    life.hold_network_mode(self).await;
                }
                Event::ModemGone => break End::ModemGone,
                Event::Stop => break End::Stop,
            }
        };
        // A modem that went away took the session, and leaves nothing to lock.
        if !matches!(end, End::ModemGone) {
            life.stop_gnss().await;
        }
        self.bus
            .update_location(|p| *p = LocationProps::with_state("unavailable"));
        life.end_session().await;
        life.main.close_phonebook(self);
        if let Some(second) = &mut life.second {
            second.close_phonebook(self);
        }
        // The modem's calls went with it.
        let slots: BTreeSet<u8> = life.calls.iter().map(|t| t.slot).collect();
        for slot in slots {
            update_calls(self, &mut life.calls, slot, Vec::new());
        }
        self.bus.publish_other_sim(None);
        self.publish_data(if self.settings.data_enabled {
            "connecting"
        } else {
            "off"
        });
        Ok(end)
    }
}

/// `event` at that time; never without one.
async fn at(time: Option<Instant>, event: Event) -> Event {
    match time {
        Some(time) => Timer::at(time).await,
        None => future::pending().await,
    };
    event
}

/// The usim on the SIM in `slot` (1-based) among `cards`, if there is one.
fn slot_usim(cards: &[sim::Card], slot: u8) -> Option<sim::App> {
    cards
        .get(usize::from(slot).wrapping_sub(1))
        .filter(|card| card.state == sim::CARD_PRESENT)
        .and_then(|card| card.usim().cloned())
}

/// Which slots' SIMs run, as the first subscription and as the second.
/// `usims` has the slots that hold one. The first is the chosen main SIM;
/// where its slot is empty, the other SIM, so that a phone with one SIM
/// works whichever slot it is in. The second runs only on a modem that keeps
/// two SIMs on the network.
fn arrange(usims: &[u8], settings: &Settings, dual: bool) -> (u8, Option<u8>) {
    let used = |slot: &u8| usims.contains(slot) && *slot != settings.sim_off;
    let main = settings.sim_slot;
    let other = SIM_SLOTS.filter(|&slot| slot != main).find(used);
    match other {
        Some(other) if !used(&main) => (other, None),
        other => (main, other.filter(|_| dual)),
    }
}

/// The slots that hold a SIM with a usim.
fn usim_slots(cards: &[sim::Card]) -> Vec<u8> {
    SIM_SLOTS
        .filter(|&slot| slot_usim(cards, slot).is_some())
        .collect()
}

/// Runs `attempt` until the modem is ready for it. While the modem answers
/// that it is not ready yet, dmail asks again every `READY_POLL` for at most
/// `READY_WAIT`; any other error ends it. Errors carry the step that failed.
async fn when_ready<T, F>(mut attempt: impl FnMut() -> F) -> Result<T, (&'static str, qmi::Error)>
where
    F: Future<Output = Result<T, (&'static str, qmi::Error)>>,
{
    let start = Instant::now();
    let mut last = None;
    loop {
        match attempt().await {
            Err((step, e)) if e.not_ready() && start.elapsed() < READY_WAIT => {
                let seen = Some((step, e.to_string()));
                if seen != last {
                    log(format!("{step}: {e}, the modem is not ready yet"));
                    last = seen;
                }
                Timer::after(READY_POLL).await;
            }
            Ok(value) => {
                if let Some((step, _)) = last {
                    let waited = start.elapsed().as_secs_f32();
                    log(format!("{step}: ready after {waited:.1} s"));
                }
                return Ok(value);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Puts the modem online (or low power when radio is disabled) and asks for
/// the indications dmail follows. Every step is safe to repeat. Returns
/// whether the modem has 5G, and with it a mode to prefer.
async fn configure(
    m: &Modem,
    main: &Line,
    radio_enabled: bool,
    preferred_mode: network::PreferredMode,
) -> Result<bool, (&'static str, qmi::Error)> {
    let mode = modem::operating_mode(&m.dms)
        .await
        .map_err(|e| ("operating mode", e))?;
    if radio_enabled && mode != modem::ONLINE {
        modem::set_online(&m.dms)
            .await
            .map_err(|e| ("going online", e))?;
    } else if !radio_enabled && mode == modem::ONLINE {
        modem::set_low_power(&m.dms)
            .await
            .map_err(|e| ("going low power", e))?;
    }
    let has_nr = match modem::has_nr(&m.dms).await {
        Err(e) if e.not_ready() => return Err(("modem capabilities", e)),
        Err(e) => {
            log(format!("modem capabilities: {e}"));
            false
        }
        Ok(has_nr) => has_nr,
    };
    // The modem keeps the mode while only dmail starts over.
    if has_nr && let Err(e) = network::set_mode_preference(&main.nas, preferred_mode).await {
        if e.not_ready() {
            return Err(("preferred mode", e));
        }
        log(format!("preferred mode {}: {e}", preferred_mode.as_str()));
    }
    main.configure().await?;
    sim::report_status(&m.uim)
        .await
        .map_err(|e| ("SIM events", e))?;
    Ok(has_nr)
}

/// What the usim's PIN1 state means; None while it settles.
fn sim_state(usim: &sim::App) -> Option<Sim> {
    match usim.pin1 {
        Pin::NotInitialized => None,
        Pin::Required | Pin::Blocked | Pin::PermanentlyBlocked => Some(Sim::Locked),
        _ => Some(Sim::Ready),
    }
}

/// A call the modem lists, as dmail follows it.
#[derive(Clone)]
pub(crate) struct Tracked {
    /// With its id on the bus.
    pub(crate) call: voice::Call,
    /// The slot of the SIM it is on.
    pub(crate) slot: u8,
    /// When it first showed and connected (never until then).
    pub(crate) started: Moment,
    pub(crate) connected: Moment,
    /// Turned down here, with Hangup while it rang.
    pub(crate) declined: bool,
}

fn bus_call(t: &Tracked) -> bus::Call {
    let direction = if t.call.incoming { "in" } else { "out" };
    (
        t.call.id,
        t.call.number.clone(),
        direction.into(),
        t.call.state.as_str().into(),
        t.connected,
    )
}

fn call_error(e: qmi::Error) -> Error {
    Error::Failed(format!("the modem refused: {e}"))
}

/// Puts a call that ended in the log, and announces it.
fn log_call(d: &Daemon<'_>, t: &Tracked) {
    let outcome = match (t.call.incoming, t.connected != Moment::NEVER, t.declined) {
        (_, true, _) => "answered",
        (true, false, true) => "declined",
        (true, false, false) => "missed",
        (false, false, _) => "unanswered",
    };
    let times = (t.started.date(), t.connected.date(), now());
    let logged =
        d.store
            .lock()
            .unwrap()
            .log_call(&t.call.number, t.call.incoming, outcome, t.slot, times);
    match logged {
        Ok(Some(id)) => d.bus.call_logged(id),
        Ok(None) => {}
        Err(e) => log(format!("logging call {}: {e}", t.call.id)),
    }
}

/// Takes the modem's list of calls on the SIM in `slot`, leaving the other
/// SIM's alone: publishes Voice1.Calls, and logs each call that ended or left
/// the list, with CallEnded.
pub(crate) fn update_calls(
    d: &Daemon<'_>,
    calls: &mut Vec<Tracked>,
    slot: u8,
    listed: Vec<voice::Call>,
) {
    let (mut kept, calls_here): (Vec<_>, Vec<_>) = std::mem::take(calls)
        .into_iter()
        .partition(|t| t.slot != slot);
    let mut ended = Vec::new();
    for mut call in listed {
        let was = calls_here.iter().find(|t| t.call.id == call.id);
        if call.number.is_empty() {
            call.number = was.map(|t| t.call.number.clone()).unwrap_or_default();
        }
        let mut connected = was.map_or(Moment::NEVER, |t| t.connected);
        if connected == Moment::NEVER && call.state == voice::State::Active {
            connected = Moment::now();
        }
        if was.map(|t| t.call.state) != Some(call.state) {
            log(format!("call {}: {}", call.id, call.state.as_str()));
        }
        let tracked = Tracked {
            started: was.map_or_else(Moment::now, |t| t.started),
            connected,
            declined: was.is_some_and(|t| t.declined),
            slot,
            call,
        };
        match tracked.call.state {
            voice::State::Ended if was.is_some() => ended.push(tracked),
            voice::State::Ended => {}
            _ => kept.push(tracked),
        }
    }
    for t in &calls_here {
        let gone = |list: &[Tracked]| list.iter().all(|k| k.call.id != t.call.id);
        if gone(&kept) && gone(&ended) {
            log(format!("call {}: ended", t.call.id));
            ended.push(t.clone());
        }
    }
    *calls = kept;
    d.bus
        .publish_calls(calls.iter().map(|t| (bus_call(t), t.slot)).collect());
    for t in &ended {
        d.bus.call_ended(&bus_call(t));
        log_call(d, t);
    }
}

pub(crate) async fn fail_send(bus: &Bus, store: &Mutex<Store>, id: u64) {
    if let Err(e) = store.lock().unwrap().set_state(id, "failed") {
        log(format!("SMS {id}: {e}"));
    }
    bus.message_changed(id, "failed");
}

/// Runs the device's `modem-setup`, if it has one.
pub(crate) async fn run_setup() -> Result<(), String> {
    if !Path::new(SETUP).exists() {
        return Ok(());
    }
    let mut child = std::process::Command::new(SETUP)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("{SETUP}: {e}"))?;
    let pid = child.id() as libc::pid_t;
    let wait = blocking::unblock(move || child.wait());
    let timeout = async {
        Timer::after(SETUP_TIMEOUT).await;
        None
    };
    match future::or(async { Some(wait.await) }, timeout).await {
        Some(Ok(status)) if status.success() => Ok(()),
        Some(Ok(status)) => Err(format!("modem-setup: {status}")),
        Some(Err(e)) => Err(format!("modem-setup: {e}")),
        None => {
            // SAFETY: plain kill(2). The waiting thread still holds the child,
            // so the pid cannot have been reused.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            Err(format!(
                "modem-setup still running after {} s",
                SETUP_TIMEOUT.as_secs()
            ))
        }
    }
}

/// Waits until every service dmail uses is up. Returns the lookup, which keeps
/// reporting, and the services found, the lowest instance of each.
async fn wait_services() -> Result<(Lookup, HashMap<u32, Addr>), String> {
    let lookup = Lookup::new(0)
        .await
        .map_err(|e| format!("QRTR lookup: {e}"))?;
    let deadline = Instant::now() + SERVICES_TIMEOUT;
    let mut found: HashMap<u32, Service> = HashMap::new();
    while found.len() < NEEDED.len() {
        let timeout = async {
            Timer::at(deadline).await;
            None
        };
        match future::or(async { Some(lookup.next().await) }, timeout).await {
            Some(Ok(QrtrEvent::Up(s))) if NEEDED.contains(&s.id) => {
                if found.get(&s.id).is_none_or(|old| s.instance < old.instance) {
                    found.insert(s.id, s);
                }
            }
            Some(Ok(QrtrEvent::Down(s))) => found.retain(|_, old| old.addr != s.addr),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(format!("QRTR lookup: {e}")),
            None => {
                let missing: Vec<_> = NEEDED
                    .iter()
                    .filter(|id| !found.contains_key(id))
                    .map(|&id| service::name(id).unwrap_or("?"))
                    .collect();
                return Err(format!(
                    "modem services missing after {} s: {}",
                    SERVICES_TIMEOUT.as_secs(),
                    missing.join(", ")
                ));
            }
        }
    }
    let found = found.into_iter().map(|(id, s)| (id, s.addr)).collect();
    Ok((lookup, found))
}

/// Resolves when a service dmail uses registers after the first listing:
/// the modem started again, by kernel recovery or by hand. Never resolves if
/// the name service cannot be followed.
async fn modem_restarted() {
    let lookup = match Lookup::new(0).await {
        Ok(lookup) => lookup,
        Err(e) => {
            log(format!("QRTR lookup: {e}"));
            return future::pending().await;
        }
    };
    let mut listed = false;
    loop {
        match lookup.next().await {
            Ok(QrtrEvent::Listed) => listed = true,
            Ok(QrtrEvent::Up(s)) if listed && NEEDED.contains(&s.id) => return,
            Ok(_) => {}
            Err(e) => {
                log(format!("QRTR lookup: {e}"));
                return future::pending().await;
            }
        }
    }
}

/// Passes a client's indications on as events.
fn forward(
    ex: &LocalExecutor<'static>,
    client: Rc<Client>,
    wrap: impl Fn(Message) -> Event + 'static,
    tx: Sender<Event>,
) -> Task<()> {
    ex.spawn(async move {
        loop {
            let event = match client.indication().await {
                Ok(msg) => wrap(msg),
                Err(e) => {
                    log(format!("QMI socket: {e}"));
                    Event::ModemGone
                }
            };
            let gone = matches!(event, Event::ModemGone);
            if tx.send(event).await.is_err() || gone {
                return;
            }
        }
    })
}

/// Reports the modem going away: any service dmail uses leaving.
fn watch_services(
    ex: &LocalExecutor<'static>,
    lookup: Lookup,
    found: HashMap<u32, Addr>,
    tx: Sender<Event>,
) -> Task<()> {
    ex.spawn(async move {
        loop {
            match lookup.next().await {
                Ok(QrtrEvent::Down(s)) if found.get(&s.id) == Some(&s.addr) => break,
                Ok(_) => {}
                Err(e) => {
                    log(format!("QRTR lookup: {e}"));
                    break;
                }
            }
        }
        let _ = tx.send(Event::ModemGone).await;
    })
}

/// The remote processor named `modem` under `class`, if there is one.
fn modem_remoteproc(class: &Path) -> Option<PathBuf> {
    std::fs::read_dir(class)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|p| std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "modem"))
}

/// Reports the modem crashing. modem-setup turns kernel recovery off, and
/// the kernel then leaves a crashed modem's services registered: QRTR never
/// reports them leaving, so watch_services alone would wait forever. The
/// remoteproc's state says `crashed` instead, and the kernel notifies the
/// attribute when it changes, so a thread sleeps in poll() on it until then.
/// A modem without a remoteproc is followed through QRTR only.
fn watch_crash(ex: &LocalExecutor<'static>, tx: Sender<Event>) -> Task<()> {
    ex.spawn(async move {
        let Some(rproc) = modem_remoteproc(Path::new(REMOTEPROC)) else {
            return;
        };
        // Dropped with this task, when the modem's life ends another way:
        // it wakes the thread, which then returns.
        let cancel = match Cancel::new() {
            Ok(cancel) => cancel,
            Err(e) => {
                log(format!("following the modem's state: {e}"));
                return;
            }
        };
        let fd = cancel.0.clone();
        let state = rproc.join("state");
        match blocking::unblock(move || wait_crashed(&state, &fd)).await {
            Ok(true) => {
                log("the modem crashed");
                let _ = tx.send(Event::ModemGone).await;
            }
            Ok(false) => {}
            Err(e) => log(format!("following the modem's state: {e}")),
        }
        drop(cancel);
    })
}

/// An eventfd that wakes wait_crashed when it is dropped.
struct Cancel(Arc<std::os::fd::OwnedFd>);

impl Cancel {
    fn new() -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: eventfd() returns a new descriptor, or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd is a new descriptor that nothing else owns.
        Ok(Self(Arc::new(unsafe {
            std::os::fd::OwnedFd::from_raw_fd(fd)
        })))
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let one = 1u64.to_ne_bytes();
        // SAFETY: writes 8 bytes from a live buffer to an owned eventfd.
        unsafe { libc::write(self.0.as_raw_fd(), one.as_ptr().cast(), one.len()) };
    }
}

/// Returns true once `state` reads `crashed`, false once `cancel` is
/// signalled. Each read rearms the sysfs notification; poll() then wakes on
/// the next change (POLLPRI) or on `cancel` (POLLIN).
fn wait_crashed(state: &Path, cancel: &std::os::fd::OwnedFd) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::open(state)?;
    let mut buf = [0u8; 32];
    loop {
        let n = file.read_at(&mut buf, 0)?;
        if buf[..n].trim_ascii() == b"crashed" {
            return Ok(true);
        }
        let mut fds = [
            libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: fds is a live array of two pollfd.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[1].revents != 0 {
            return Ok(false);
        }
    }
}

/// Reports changes to the routing table, for cellular DNS.
fn watch_routes(ex: &LocalExecutor<'static>, routes: RouteWatch, tx: Sender<Event>) -> Task<()> {
    ex.spawn(async move {
        loop {
            if let Err(e) = routes.changed().await {
                log(format!("following routes: {e}"));
                return;
            }
            if tx.send(Event::Routes).await.is_err() {
                return;
            }
        }
    })
}

/// What the SIMs share, and the main SIM's data.
struct Modem {
    dms: Rc<Client>,
    uim: Rc<Client>,
    wds: Rc<Client>,
    dpm: Rc<Client>,
    wda: Rc<Client>,
    services: HashMap<u32, Addr>,
}

/// One SIM in use, on one of the modem's subscriptions.
struct Line {
    sub: Subscription,
    uim: Rc<Client>,
    /// These speak for the subscription: see `Subscription::bind`.
    dms: Rc<Client>,
    nas: Rc<Client>,
    wms: Rc<Client>,
    voice: Rc<Client>,
    sim: Sim,
    /// With its slot. Modem1's for the main SIM.
    props: ModemProps,
    /// The country code of the network it is on.
    mcc: Option<u16>,
    /// While the SIM is open.
    phonebook: Option<Phonebook>,
    _tasks: Vec<Task<()>>,
}

/// What dmail holds for one life of the modem.
struct Life {
    m: Modem,
    /// The main SIM's.
    main: Line,
    /// The other SIM's, while both run.
    second: Option<Line>,
    /// The modem keeps two SIMs on the network.
    dual: bool,
    /// The SIMs to run changed during a call: they change once it ends.
    rearrange: bool,
    netlink: Netlink,
    endpoint: data::Endpoint,
    /// The data port's framing, from the device file.
    qmap: Qmap,
    /// Registered with packet service attached.
    attached: bool,
    /// The data port is open and framed; once per modem life.
    port_ready: bool,
    apn: Option<String>,
    /// The packet data handle of the running session.
    session: Option<u32>,
    retry: Duration,
    retry_at: Option<Instant>,
    /// The main SIM changed: until it attached, or then, it registers on 4G
    /// and 5G alone. See DESIGN.md, Dual SIM.
    fast_until: Option<Instant>,
    /// The network refused packet service: no retries until it attaches again.
    refused: bool,
    /// The session's DNS servers, and whether resolved sends every lookup to
    /// them (None until it was told).
    dns: Vec<std::net::IpAddr>,
    dns_default: Option<bool>,
    /// The running session's IP family: data::IPV4, or data::IPV6 where
    /// the network refuses IPv4 on the APN.
    family: u8,
    /// The modem's calls, on either SIM.
    calls: Vec<Tracked>,
    ims: Registration,
    /// The modem's GNSS engine, if it has one.
    gnss: Option<Gnss>,
    events: Sender<Event>,
    _tasks: Vec<Task<()>>,
}

/// The place a GNSS engine goes by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hint {
    /// Its own, from a fix.
    Own,
    /// Where the phone last was.
    Last,
    /// A city of the country it is in.
    Country,
}

/// The modem's GNSS engine, and dmail's session on it while anyone wants
/// location.
struct Gnss {
    addr: Addr,
    /// The session's client, and the task that passes its reports on.
    session: Option<(Rc<Client>, Task<()>)>,
    /// The last report's status, to log changes only.
    status: Option<u32>,
    /// The session's last satellite report, and the signals its last fix used.
    satellites: Vec<location::Satellite>,
    used: Vec<(u16, u64)>,
    /// The running XTRA refresh, and when the last one failed.
    xtra: Option<Task<()>>,
    xtra_failed: Rc<Cell<Option<Instant>>>,
    /// The place the session's engine goes by, and since when; None before
    /// its first report.
    hint: Option<(Hint, Instant)>,
    /// The place kept on disk, as far as this modem life knows.
    place: Option<Place>,
}

impl Gnss {
    /// Gives the engine fresh predicted orbits unless it has them, a refresh
    /// runs, or the last one failed less than `XTRA_RETRY` ago.
    fn refresh_xtra(&mut self, d: &Daemon<'_>) {
        if self.xtra.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        if self
            .xtra_failed
            .get()
            .is_some_and(|at| at.elapsed() < XTRA_RETRY)
        {
            return;
        }
        let (addr, dir, failed) = (self.addr, d.state_dir.clone(), self.xtra_failed.clone());
        self.xtra = Some(d.ex.spawn(async move {
            match refresh_xtra(addr, dir).await {
                Ok(Some(done)) => log(format!("location: predicted orbits {done}")),
                Ok(None) => {}
                Err(e) => {
                    log(format!("location: predicted orbits: {e}"));
                    failed.set(Some(Instant::now()));
                }
            }
        }));
    }

    /// Tells an engine that does not know its place where the phone last was;
    /// then, each time a place brought no fix within `HINT_TIME`, the other
    /// one: a city of the country whose network (`mcc`) the phone is on, and
    /// back. An engine with a place of its own, from a fix in this session or
    /// shortly before it, is left alone: a tunnel is no reason to doubt it.
    fn guide(&mut self, d: &Daemon<'_>, r: &location::Report, mcc: Option<u16>) {
        let wanted = match self.hint {
            Some((Hint::Own, _)) => return,
            _ if r.is_fix() => Hint::Own,
            None if r.accuracy.is_some_and(|a| a < place::OWN) => Hint::Own,
            None => Hint::Last,
            Some((_, since)) if since.elapsed() < HINT_TIME => return,
            Some((Hint::Last, _)) => Hint::Country,
            Some((Hint::Country, _)) => Hint::Last,
        };
        let last = || place::load(&d.state_dir).map(|p| (Hint::Last, p));
        let country = || place::of_country(mcc).map(|p| (Hint::Country, p));
        let found = match wanted {
            Hint::Own => None,
            Hint::Last => last().or_else(country),
            Hint::Country => country().or_else(last),
        };
        self.hint = Some((found.map_or(wanted, |(hint, _)| hint), Instant::now()));
        let Some((hint, place)) = found else {
            return;
        };
        if hint == Hint::Last {
            self.place = Some(place);
        }
        let addr = self.addr;
        d.ex.spawn(async move {
            let told = async {
                let ctl = Client::new(addr)?;
                location::inject_position(&ctl, place.latitude(), place.longitude(), place::RADIUS)
                    .await
            };
            let what = match hint {
                Hint::Country => "a city of the country",
                _ => "where the phone last was",
            };
            match told.await {
                Ok(()) => log(format!("location: told the engine {what}")),
                Err(e) => log(format!("location: telling the engine {what}: {e}")),
            }
        })
        .detach();
    }

    /// Keeps the area of a fix once it is another than the kept one.
    fn keep_place(&mut self, d: &Daemon<'_>, fix: &bus::Fix) {
        let place = Place::of(fix.latitude, fix.longitude, fix.accuracy);
        if place.is_none() || place == self.place || locked::is_locked() {
            return;
        }
        // Remembered even when the disk refuses, not to try each second.
        self.place = place;
        if let Some(place) = place
            && let Err(e) = place::save(&d.state_dir, place)
        {
            log(format!("location: keeping the place: {e}"));
        }
    }
}

/// What a refresh did, or None when the engine's orbits were current.
async fn refresh_xtra(addr: Addr, dir: PathBuf) -> Result<Option<String>, String> {
    let ctl = Client::new(addr).map_err(|e| format!("QMI client: {e}"))?;
    let validity = location::xtra_validity(&ctl)
        .await
        .map_err(qmi_error("validity"))?;
    let now = now().max(0) as u64;
    if let Some((start, hours)) = validity
        && now.saturating_sub(start) < xtra::MAX_AGE.as_secs()
        && start + u64::from(hours) * 3600 > now
    {
        return Ok(None);
    }
    let (data, source) = match xtra::fresh(&dir) {
        Some(data) => (data, "kept"),
        None => {
            let downloaded = blocking::unblock(move || xtra::download(&dir)).await?;
            (downloaded, "downloaded")
        }
    };
    location::inject_xtra(&ctl, &data)
        .await
        .map_err(qmi_error("injecting"))?;
    let covered = match location::xtra_validity(&ctl).await {
        Ok(Some((start, hours))) => format!(
            ", {hours} h from {} h ago",
            now.saturating_sub(start) / 3600
        ),
        Ok(None) => ", but the engine reports none".into(),
        Err(e) => format!(", validity: {e}"),
    };
    Ok(Some(format!(
        "{source}, {} KiB{covered}",
        data.len() / 1024
    )))
}

/// The slot of the SIM the AT and SIT backends run: neither reaches the
/// other one yet. See DESIGN.md, Dual SIM.
pub(crate) const ONE_SLOT: u8 = 1;

/// Those backends' answer to choosing the main SIM, or using a SIM or not.
pub(crate) fn one_sim(slot: u8, used: bool) -> Result<(), Error> {
    if slot == ONE_SLOT && used {
        return Ok(());
    }
    Err(Error::NotSupported(format!(
        "only the SIM in slot {ONE_SLOT} works on this modem"
    )))
}

fn not_used(slot: u8) -> Error {
    Error::NotReady(format!("the SIM in slot {slot} is not in use"))
}

impl Line {
    /// Clients of their own for the second subscription, bound to it.
    async fn second(m: &Modem, slot: u8, radio_powered: bool) -> Result<Self, String> {
        let sub = Subscription::Second;
        let bound = async |id: u32| {
            let client = Client::new(m.services[&id]).map_err(|e| format!("QMI client: {e}"))?;
            let name = service::name(id).unwrap_or("?");
            sub.bind(&client, id)
                .await
                .map_err(|e| format!("binding {name}: {e}"))?;
            Ok::<_, String>(Rc::new(client))
        };
        Ok(Self {
            sub,
            uim: m.uim.clone(),
            dms: bound(service::DMS).await?,
            nas: bound(service::NAS).await?,
            wms: bound(service::WMS).await?,
            voice: bound(service::VOICE).await?,
            sim: Sim::Missing,
            props: ModemProps {
                radio_powered,
                ..ModemProps::starting(slot)
            },
            mcc: None,
            phonebook: None,
            _tasks: Vec::new(),
        })
    }

    /// Names the first subscription on the main SIM's clients, which speak
    /// for it unbound while it is the only one.
    async fn bind(&self) -> Result<(), qmi::Error> {
        self.sub.bind(&self.nas, service::NAS).await?;
        self.sub.bind(&self.wms, service::WMS).await?;
        self.sub.bind(&self.voice, service::VOICE).await
    }

    /// Sets what registration starts from and asks for the indications dmail
    /// follows. Safe to repeat.
    async fn configure(&self) -> Result<(), (&'static str, qmi::Error)> {
        // Until IMS registers: see DESIGN.md, Boot, step 4.
        network::set_voice_preference(
            &self.nas,
            network::DATA_CENTRIC,
            network::VOICE_CS_PREFERRED,
        )
        .await
        .map_err(|e| ("voice preference", e))?;
        network::report_changes(&self.nas)
            .await
            .map_err(|e| ("NAS indications", e))?;
        voice::report_calls(&self.voice)
            .await
            .map_err(|e| ("call events", e))?;
        wms::report_new_messages(&self.wms)
            .await
            .map_err(|e| ("SMS events", e))
    }

    /// Passes its clients' indications on as events.
    fn follow(&mut self, ex: &LocalExecutor<'static>, tx: &Sender<Event>) {
        let sub = self.sub;
        self._tasks.extend([
            forward(
                ex,
                self.nas.clone(),
                move |m| Event::Nas(sub, m),
                tx.clone(),
            ),
            forward(
                ex,
                self.wms.clone(),
                move |m| Event::Wms(sub, m),
                tx.clone(),
            ),
            forward(
                ex,
                self.voice.clone(),
                move |m| Event::Voice(sub, m),
                tx.clone(),
            ),
        ]);
    }

    /// Logs, naming the SIM when it is not the main one.
    fn log(&self, what: impl std::fmt::Display) {
        match self.sub {
            Subscription::First => log(what),
            Subscription::Second => log(format!("SIM {}: {what}", self.props.sim_slot)),
        }
    }

    fn publish(&self, d: &Daemon<'_>) {
        match self.sub {
            Subscription::First => d.publish_modem(&self.props),
            Subscription::Second => d.bus.publish_other_sim(Some(&self.props)),
        }
    }

    /// Opens the provisioning session on `usim` and reads whether it wants a
    /// PIN.
    async fn open_sim(&mut self, mut usim: sim::App) -> Result<(), String> {
        let slot = self.props.sim_slot;
        sim::activate(&self.uim, self.sub.session(), slot, &usim.aid)
            .await
            .map_err(qmi_error("SIM session"))?;
        // The PIN state settles a moment after the session opens.
        for _ in 0..10 {
            if sim_state(&usim).is_some() {
                break;
            }
            Timer::after(Duration::from_secs(1)).await;
            let status = sim::card_status(&self.uim)
                .await
                .map_err(qmi_error("SIM status"))?;
            usim = slot_usim(&status.cards, slot).unwrap_or(usim);
        }
        self.props.pin_retries = usim.pin1_retries.into();
        self.sim = sim_state(&usim).unwrap_or(Sim::Ready);
        Ok(())
    }

    /// Reads the SIM that just opened.
    fn open_phonebook(&mut self, d: &Daemon<'_>) {
        let files = sim::SimFiles(self.uim.clone(), self.sub);
        self.phonebook = Some(Phonebook::open(d.ex, d.bus.clone(), files));
        d.bus.contacts_changed();
    }

    /// Forgets what was read from a SIM no longer open.
    fn close_phonebook(&mut self, d: &Daemon<'_>) {
        if self.phonebook.take().is_some() {
            d.bus.contacts_changed();
        }
    }

    /// The open SIM's own number, for Number.
    async fn read_number(&mut self) {
        self.props.number = match modem::msisdn(&self.dms).await {
            Ok(number) => number.unwrap_or_default(),
            Err(e) => {
                self.log(format!("own number: {e}"));
                String::new()
            }
        };
    }

    /// Takes in what the SIM and the modem stored while dmail was not
    /// listening.
    fn import_stored(&self, d: &Daemon<'_>) -> impl Future<Output = ()> + 'static {
        let (bus, store) = (d.bus.clone(), d.store.clone());
        import_stored(bus, store, self.wms.clone(), self.props.sim_slot)
    }

    /// Reads registration, and the signal when the radio changed; publishes
    /// it. Whether packet service is attached.
    async fn refresh_network(&mut self, d: &Daemon<'_>) -> bool {
        self.props.radio_powered = d.settings.radio_enabled;
        if !d.settings.radio_enabled {
            self.props.state = "off".into();
            self.props.technology = "none".into();
            self.props.signal = 0;
            self.props.operator.clear();
            self.props.roaming = false;
            self.props.attached = false;
            self.mcc = None;
            self.publish(d);
            return false;
        }
        let serving = match self.sub {
            Subscription::First => network::serving(&self.nas).await,
            Subscription::Second => network::second_serving(&self.nas).await,
        };
        match serving {
            Ok(s) => self.take_serving(&s).await,
            Err(e) => self.log(format!("serving system: {e}")),
        }
        self.publish(d);
        self.props.attached
    }

    async fn take_serving(&mut self, s: &network::Serving) {
        let technology = match network::shown_technology(&self.nas, s).await {
            Ok(technology) => technology,
            Err(e) => {
                self.log(format!("system info: {e}"));
                s.technology()
            }
        }
        .as_str();
        self.mcc = s.plmn.as_ref().filter(|_| s.registered()).map(|p| p.0);
        let props = &mut self.props;
        let radio_changed = technology != props.technology;
        let was = (
            props.state.clone(),
            props.technology.clone(),
            props.attached,
        );
        props.technology = technology.into();
        props.operator = match &s.plmn {
            Some((_, _, name)) if s.registered() => name.clone(),
            _ => String::new(),
        };
        props.roaming = s.registered() && s.roaming.unwrap_or(false);
        props.state = match self.sim {
            Sim::Missing => "no-sim",
            Sim::Locked => "locked",
            Sim::Ready if s.registered() => "registered",
            Sim::Ready => "searching",
        }
        .into();
        props.attached = s.registered() && s.packet_attached();
        let (state, attached) = (props.state.clone(), props.attached);
        if was != (state.clone(), technology.into(), attached) {
            let packet = if attached { "attached" } else { "detached" };
            self.log(format!(
                "network: {state}, {technology}, packet service {packet}"
            ));
        }
        if radio_changed {
            self.props.signal = match network::signal(&self.nas).await {
                Ok(signal) => signal.unwrap_or(0),
                Err(e) => {
                    self.log(format!("signal: {e}"));
                    0
                }
            };
        }
    }

    /// One PIN attempt. The PIN goes no further than the modem. Publishes
    /// nothing: the caller answers first.
    async fn unlock(&mut self, pin: String) -> Result<(), Error> {
        if self.sim != Sim::Locked {
            return Err(Error::NotReady("the SIM is not locked".into()));
        }
        let verified = sim::verify_pin1(&self.uim, self.sub.session(), pin.as_bytes()).await;
        drop(pin);
        let (outcome, retries) = verified.map_err(|e| Error::Failed(e.to_string()))?;
        if let Some((left, _)) = retries {
            self.props.pin_retries = left.into();
        }
        match outcome {
            Ok(()) => {
                self.sim = Sim::Ready;
                Ok(())
            }
            Err(e) => Err(Error::WrongPin(format!(
                "{e}; {} tries left",
                self.props.pin_retries
            ))),
        }
    }
}

impl Life {
    fn line(&mut self, sub: Subscription) -> Option<&mut Line> {
        match sub {
            Subscription::First => Some(&mut self.main),
            Subscription::Second => self.second.as_mut(),
        }
    }

    /// The line that runs the SIM in `slot`.
    fn line_at(&mut self, slot: u8) -> Option<&mut Line> {
        std::iter::once(&mut self.main)
            .chain(&mut self.second)
            .find(|line| line.props.sim_slot == slot)
    }

    /// The voice client for a call by its bus id, and the modem's id for it.
    fn call_line(&mut self, id: u8) -> Result<(Rc<Client>, u8), Error> {
        let (sub, modem_id) = Subscription::of_call(id);
        self.line(sub)
            .map(|line| (line.voice.clone(), modem_id))
            .ok_or_else(|| Error::InvalidArgs(format!("no call {id}")))
    }

    async fn cards(&self) -> Result<sim::Status, String> {
        sim::card_status(&self.m.uim)
            .await
            .map_err(qmi_error("SIM status"))
    }

    /// Opens the primary provisioning session on the main SIM. A session on
    /// another slot ends first, so data never goes out on the SIM the user
    /// did not choose. Returns the slot of the SIM to run beside it.
    async fn open_main(&mut self, d: &Daemon<'_>) -> Result<Option<u8>, String> {
        let status = self.cards().await?;
        let (slot, second) = arrange(&usim_slots(&status.cards), &d.settings, self.dual);
        self.main.props.sim_slot = slot;
        // Best effort: some modems answer Internal, and the activation
        // below names the slot again whatever this did.
        if status.primary.is_some_and(|s| s != slot)
            && let Err(e) = sim::deactivate(&self.m.uim, sim::SESSION_PRIMARY_GW).await
        {
            log(format!("ending the SIM session: {e}"));
        }
        let Some(usim) = slot_usim(&status.cards, slot) else {
            self.main.sim = Sim::Missing;
            return Ok(second);
        };
        // It can still run as the second one; it becomes the primary.
        if status.secondary == Some(slot) {
            sim::deactivate(&self.m.uim, sim::SESSION_SECONDARY_GW)
                .await
                .map_err(qmi_error("ending the second SIM session"))?;
        }
        self.main.open_sim(usim).await?;
        Ok(second)
    }

    /// Runs the SIM in `slot` beside the main one, or none. A modem that
    /// refuses runs one SIM at a time from then on.
    async fn run_second(&mut self, d: &Daemon<'_>, slot: Option<u8>) {
        let mut refused = false;
        if let Some(slot) = slot {
            match self.open_second(d, slot).await {
                Ok(()) => return,
                Err(e) => log(format!("one SIM at a time, SIM {slot} is not used: {e}")),
            }
            refused = true;
        }
        // One SIM on the network: a second one searching costs power.
        if self.dual
            && subscription::dual_standby(&self.main.nas)
                .await
                .unwrap_or(false)
            && let Err(e) = subscription::set_dual_standby(&self.main.nas, false).await
        {
            log(format!("ending dual standby: {e}"));
        }
        self.dual &= !refused;
        let status = match self.cards().await {
            Ok(status) => status,
            Err(e) => return log(e),
        };
        // Left by an earlier dmail.
        if status.secondary.is_some()
            && let Err(e) = sim::deactivate(&self.m.uim, sim::SESSION_SECONDARY_GW).await
        {
            log(format!("ending the second SIM session: {e}"));
        }
        self.publish_unused(d, &usim_slots(&status.cards));
    }

    /// Publishes a SIM in the phone that is not used, or that there is none.
    fn publish_unused(&self, d: &Daemon<'_>, usims: &[u8]) {
        if self.second.is_some() {
            return;
        }
        let main = self.main.props.sim_slot;
        let unused = usims.iter().find(|&&slot| slot != main);
        let props = unused.map(|&slot| ModemProps::disabled(slot));
        d.bus.publish_other_sim(props.as_ref());
    }

    /// Puts the SIM in `slot` on the network as the second subscription.
    /// What its registration starts from is set before its session opens. An
    /// error when the modem runs no second one; a SIM that cannot be opened
    /// yet is tried again on its next status indication.
    async fn open_second(&mut self, d: &Daemon<'_>, slot: u8) -> Result<(), String> {
        log(format!(
            "running the SIM in slot {slot} beside the main one"
        ));
        let mut line = Line::second(&self.m, slot, d.settings.radio_enabled).await?;
        if !modem::imei_valid(&line.dms)
            .await
            .map_err(qmi_error("IMEI"))?
        {
            return Err("the modem has no IMEI for it".into());
        }
        self.main
            .bind()
            .await
            .map_err(qmi_error("binding the main SIM's clients"))?;
        subscription::set_dual_standby(&self.main.nas, true)
            .await
            .map_err(qmi_error("dual standby"))?;
        when_ready(|| line.configure())
            .await
            .map_err(|(step, e)| format!("{step}: {e}"))?;
        line.follow(d.ex, &self.events);
        line.publish(d);
        let opened = async {
            let status = self.cards().await?;
            if status.secondary.is_some_and(|s| s != slot)
                && let Err(e) = sim::deactivate(&self.m.uim, line.sub.session()).await
            {
                line.log(format!("ending the old SIM session: {e}"));
            }
            match slot_usim(&status.cards, slot) {
                Some(usim) => line.open_sim(usim).await,
                None => Ok(()),
            }
        };
        if let Err(e) = opened.await {
            line.log(e);
        }
        let ready = line.sim == Sim::Ready;
        self.second = Some(line);
        if ready {
            self.sim_ready(d, Subscription::Second).await;
        } else {
            self.refresh_network(d, Subscription::Second).await;
        }
        self.read_calls(d, Subscription::Second).await;
        Ok(())
    }

    /// Takes the second SIM off the network.
    async fn close_second(&mut self, d: &Daemon<'_>) {
        let Some(mut line) = self.second.take() else {
            return;
        };
        line.log("no longer in use");
        line.close_phonebook(d);
        d.bus.publish_other_sim(None);
        if let Err(e) = sim::deactivate(&self.m.uim, line.sub.session()).await {
            line.log(format!("ending its session: {e}"));
        }
    }

    /// Makes the SIM in `slot` the main one, for `rearrange_now` to apply.
    async fn choose_main(&mut self, d: &mut Daemon<'_>, slot: u8) -> Result<(), Error> {
        self.check_choice(slot).await?;
        d.set_sim_slot(slot);
        if d.settings.sim_off == slot {
            d.set_sim_off(0);
        }
        Ok(())
    }

    /// Whether the SIM in `slot` is used, for `rearrange_now` to apply.
    async fn choose_used(&mut self, d: &mut Daemon<'_>, slot: u8, used: bool) -> Result<(), Error> {
        let slots = self.check_choice(slot).await?;
        if used {
            if !self.dual && slot != self.main.props.sim_slot {
                return Err(Error::NotSupported(
                    "this modem runs one SIM at a time".into(),
                ));
            }
            if d.settings.sim_off == slot {
                d.set_sim_off(0);
            }
            return Ok(());
        }
        let Some(other) = slots.into_iter().find(|&s| s != slot) else {
            return Err(Error::NotSupported("it is the only SIM".into()));
        };
        d.set_sim_off(slot);
        if d.settings.sim_slot == slot {
            d.set_sim_slot(other);
        }
        Ok(())
    }

    /// The slots that hold SIMs, `slot` among them; an error otherwise, and
    /// during a call.
    async fn check_choice(&self, slot: u8) -> Result<Vec<u8>, Error> {
        if !self.calls.is_empty() {
            return Err(Error::NotReady("a call is on".into()));
        }
        let status = self.cards().await.map_err(Error::Failed)?;
        let slots = usim_slots(&status.cards);
        if slots.contains(&slot) {
            Ok(slots)
        } else {
            Err(Error::NotReady(format!("there is no SIM in slot {slot}")))
        }
    }

    /// The slots of the SIMs that run.
    fn running(&self) -> (u8, Option<u8>) {
        let second = self.second.as_ref().map(|line| line.props.sim_slot);
        (self.main.props.sim_slot, second)
    }

    /// Runs the SIMs the settings and the slots call for now. During a call
    /// it waits for the end.
    async fn rearrange_now(&mut self, d: &Daemon<'_>) {
        self.rearrange = !self.calls.is_empty();
        if self.rearrange {
            return;
        }
        let status = match self.cards().await {
            Ok(status) => status,
            Err(e) => return log(e),
        };
        let (main, second) = arrange(&usim_slots(&status.cards), &d.settings, self.dual);
        if (main, second) == self.running() {
            return;
        }
        self.close_second(d).await;
        if main != self.main.props.sim_slot {
            self.switch_main(d, main).await;
        }
        self.run_second(d, second).await;
    }

    /// Moves mobile data to the SIM in `slot`.
    async fn switch_main(&mut self, d: &Daemon<'_>, slot: u8) {
        log(format!("moving to the SIM in slot {slot}"));
        self.end_session().await;
        // A refusal was the old SIM's; packet service stays attached through
        // the switch, so nothing else would clear it.
        self.refused = false;
        self.retry = FIRST_RETRY;
        self.apn = None;
        self.main.sim = Sim::Missing;
        self.main.close_phonebook(d);
        self.main.props.number.clear();
        self.attached = false;
        if let Err(e) = self.open_main(d).await {
            log(e);
        }
        // One that waits for its PIN does not register yet.
        self.fast_until = (self.main.sim == Sim::Ready).then(|| Instant::now() + FAST_WAIT);
        self.hold_network_mode(d).await;
        self.start_main(d).await;
    }

    /// Follows the main SIM from its opening on.
    async fn start_main(&mut self, d: &Daemon<'_>) {
        if self.main.sim == Sim::Ready {
            self.sim_ready(d, Subscription::First).await;
        } else {
            self.refresh_network(d, Subscription::First).await;
            self.connect(d).await;
        }
    }

    /// Follows the modem's card status: a PIN entered elsewhere, a SIM taken
    /// out or put in, which can change which SIMs run.
    async fn on_uim(&mut self, d: &Daemon<'_>, msg: Message) {
        if msg.id != sim::CARD_STATUS_IND {
            return;
        }
        let status = match sim::parse_status_indication(&msg) {
            Ok(status) => status,
            Err(e) => return log(format!("SIM status: {e}")),
        };
        let usims = usim_slots(&status.cards);
        if arrange(&usims, &d.settings, self.dual) != self.running() {
            return self.rearrange_now(d).await;
        }
        self.publish_unused(d, &usims);
        for sub in [Subscription::First, Subscription::Second] {
            self.follow_sim(d, sub, &status.cards).await;
        }
    }

    async fn follow_sim(&mut self, d: &Daemon<'_>, sub: Subscription, cards: &[sim::Card]) {
        let Some(line) = self.line(sub) else {
            return;
        };
        let was = line.sim;
        let now = match slot_usim(cards, line.props.sim_slot) {
            None => Sim::Missing,
            // A SIM just put in needs its session opened first.
            Some(usim) if was == Sim::Missing => {
                if let Err(e) = line.open_sim(usim).await {
                    line.log(e);
                }
                line.sim
            }
            Some(usim) => {
                line.props.pin_retries = usim.pin1_retries.into();
                sim_state(&usim).unwrap_or(was)
            }
        };
        line.sim = now;
        if now == was {
            line.publish(d);
        } else if now == Sim::Ready {
            self.sim_ready(d, sub).await;
        } else {
            line.props.number.clear();
            line.close_phonebook(d);
            if sub == Subscription::First {
                self.end_session().await;
            }
            self.refresh_network(d, sub).await;
            if sub == Subscription::First {
                self.connect(d).await;
            }
        }
    }

    /// What follows a SIM becoming usable.
    async fn sim_ready(&mut self, d: &Daemon<'_>, sub: Subscription) {
        let Some(line) = self.line(sub) else {
            return;
        };
        line.open_phonebook(d);
        line.read_number().await;
        let import = line.import_stored(d);
        if sub == Subscription::Second {
            // Beside the rest: a SIM's storage can take many seconds, and
            // the main SIM's calls and data do not wait for it.
            line._tasks.push(d.ex.spawn(import));
            self.refresh_network(d, sub).await;
            return;
        }
        self.refresh_network(d, sub).await;
        import.await;
        self.connect(d).await;
    }

    async fn refresh_networks(&mut self, d: &Daemon<'_>) {
        for sub in [Subscription::First, Subscription::Second] {
            self.refresh_network(d, sub).await;
        }
    }

    /// Reads a SIM's registration and publishes it. Mobile data follows the
    /// main one's.
    async fn refresh_network(&mut self, d: &Daemon<'_>, sub: Subscription) {
        let Some(line) = self.line(sub) else {
            return;
        };
        let attached = line.refresh_network(d).await;
        if sub == Subscription::Second {
            return;
        }
        if attached && !self.attached {
            // Attached again: retry at once, with fresh backoff.
            self.refused = false;
            self.retry = FIRST_RETRY;
            self.retry_at = Some(Instant::now());
            self.fast_until = None;
            self.hold_network_mode(d).await;
        }
        self.attached = attached;
    }

    /// Sets the user's network mode again where the modem lost it, as it does
    /// when a SIM opens; without 2G and 3G until `fast_until`.
    async fn hold_network_mode(&self, d: &Daemon<'_>) {
        // Empty on a modem without 5G, which has no mode to prefer.
        if self.main.props.preferred_mode.is_empty() {
            return;
        }
        let nas = &self.main.nas;
        let mode = network::PreferredMode::from_code(d.settings.preferred_mode);
        let held = async {
            let had = network::mode_preference(nas).await?;
            let mask = match self.fast_until {
                Some(_) => mode.fast_mask(),
                None => mode.apply_to_mask(had),
            };
            if had != Some(mask) {
                network::set_mode_mask(nas, mask).await?;
            }
            Ok::<_, qmi::Error>((had, mask))
        };
        match held.await {
            Ok((had, mask)) if had == Some(mask) => {}
            Ok((had, mask)) => log(format!(
                "network mode was 0x{:04x}; set to 0x{mask:04x}",
                had.unwrap_or(0)
            )),
            Err(e) => log(format!("preferred mode {}: {e}", mode.as_str())),
        }
    }

    async fn on_nas(&mut self, d: &Daemon<'_>, sub: Subscription, msg: Message) {
        let Some(line) = self.line(sub) else {
            return;
        };
        match msg.id {
            network::NETWORK_REJECT => {
                let Some(r) = network::parse_reject(&msg) else {
                    return;
                };
                line.log(format!(
                    "network reject: radio {} domain {} cause {} ({})",
                    r.radio,
                    r.domain,
                    r.cause,
                    r.cause_name()
                ));
                line.props.last_reject = (r.to_string(), Moment::now());
                line.publish(d);
                // See DESIGN.md, Open: the modem will not ask again until the
                // radio cycles.
                if sub == Subscription::First && r.domain >= 2 && PS_REFUSED.contains(&r.cause) {
                    self.refused = true;
                    self.retry_at = None;
                    if d.settings.data_enabled && self.session.is_none() {
                        d.publish_data("failed");
                    }
                }
            }
            network::SIGNAL_INFO_IND => {
                if !d.settings.radio_enabled {
                    return;
                }
                if let Some(signal) =
                    network::parse_signal(&msg).filter(|&s| s != line.props.signal)
                {
                    line.props.signal = signal;
                    line.publish(d);
                }
            }
            network::SERVING_SYSTEM | network::SYSTEM_INFO_IND => {
                self.refresh_network(d, sub).await;
            }
            network::SELECTION_PREFERENCE => {
                self.hold_voice_preference(sub).await;
                if sub == Subscription::First && self.fast_until.is_some() {
                    self.hold_network_mode(d).await;
                }
            }
            _ => {}
        }
    }

    /// VoLTE preferred while IMS is registered or trying to, 2G/3G the rest
    /// of the time and always on the second SIM, which has no IMS. The
    /// carrier profile loads once the SIM opens and sets VoLTE preferred
    /// whatever IMS does: see DESIGN.md, Boot, step 4, and VoLTE.
    async fn hold_voice_preference(&mut self, sub: Subscription) {
        let ims = sub == Subscription::First && self.ims != Registration::Off;
        let Some(line) = self.line(sub) else {
            return;
        };
        let nas = &line.nas;
        let want = if ims {
            (network::VOICE_CENTRIC, network::VOICE_PS_PREFERRED)
        } else {
            (network::DATA_CENTRIC, network::VOICE_CS_PREFERRED)
        };
        match network::voice_preference(nas).await {
            Ok((Some(usage), Some(voice))) if (usage, voice) == want => {}
            Ok((usage, voice)) => {
                line.log(format!(
                    "voice preference was usage {usage:?}, voice domain {voice:?}; setting {want:?}"
                ));
                if let Err(e) = network::set_voice_preference(nas, want.0, want.1).await {
                    line.log(format!("voice preference: {e}"));
                }
            }
            Err(e) => line.log(format!("voice preference: {e}")),
        }
    }

    /// Starts VoLTE if the device has it: see DESIGN.md, VoLTE.
    async fn start_ims(&mut self, d: &Daemon<'_>, tx: Sender<Event>) -> Option<Task<()>> {
        let config = d.device.ims.clone()?;
        if let Err(e) = self.open_port(d).await {
            log(format!("VoLTE: {e}"));
            return None;
        }
        let parent = d.device.data.ipa_netdev.clone();
        let report = move |r| {
            let _ = tx.try_send(Event::Ims(r));
        };
        Some(d.ex.spawn(ims::run(config, parent, self.endpoint, self.qmap, report)))
    }

    async fn on_ims(&mut self, d: &Daemon<'_>, r: Registration) {
        if r == self.ims {
            return;
        }
        self.ims = r;
        self.main.props.ims = r.as_str().into();
        self.main.publish(d);
        self.hold_voice_preference(Subscription::First).await;
    }

    async fn on_voice(&mut self, d: &Daemon<'_>, sub: Subscription, msg: Message) {
        if msg.id != voice::ALL_CALL_STATUS_IND {
            return;
        }
        self.update_calls(d, sub, voice::parse_status(&msg));
        if self.rearrange && self.calls.is_empty() {
            self.rearrange_now(d).await;
        }
    }

    /// Reads the calls a subscription has now.
    async fn read_calls(&mut self, d: &Daemon<'_>, sub: Subscription) {
        let Some(line) = self.line(sub) else {
            return;
        };
        match voice::calls(&line.voice).await {
            Ok(calls) => self.update_calls(d, sub, calls),
            Err(e) => line.log(format!("calls: {e}")),
        }
    }

    fn update_calls(&mut self, d: &Daemon<'_>, sub: Subscription, mut listed: Vec<voice::Call>) {
        let Some(slot) = self.line(sub).map(|line| line.props.sim_slot) else {
            return;
        };
        for call in &mut listed {
            call.id = sub.call_id(call.id);
        }
        update_calls(d, &mut self.calls, slot, listed);
    }

    async fn on_wds(&mut self, d: &Daemon<'_>, msg: Message) {
        if msg.id != data::WDS_PACKET_SERVICE_STATUS || self.session.is_none() {
            return;
        }
        if let Some((data::Status::Disconnected, why)) = data::parse_status(&msg) {
            // The end of a session dmail stopped itself can come in after
            // the next one started.
            if why.client_end() {
                return;
            }
            log(format!("the network ended the data session: {why}"));
            self.session = None;
            self.drop_link();
            d.update_data(|p| {
                p.drops += 1;
                p.last_failure = (format!("The network ended it: {why}"), Moment::now());
            });
            self.schedule_retry(d).await;
        }
    }

    async fn schedule_retry(&mut self, d: &Daemon<'_>) {
        if self.refused {
            d.publish_data("failed");
            return;
        }
        d.publish_data("connecting");
        self.retry_at = Some(Instant::now() + self.retry);
        let at = Moment::now() + self.retry;
        d.update_data(|p| p.retry_at = at);
        self.retry = (self.retry * 2).min(LAST_RETRY);
    }

    /// Brings the session up if it is wanted and possible.
    async fn connect(&mut self, d: &Daemon<'_>) {
        if !d.settings.data_enabled || !d.settings.radio_enabled {
            d.publish_data("off");
            return;
        }
        if self.session.is_some() {
            return;
        }
        if self.refused {
            d.publish_data("failed");
            return;
        }
        d.publish_data("connecting");
        if self.main.sim != Sim::Ready || !self.attached {
            return;
        }
        self.retry_at = None;
        d.update_data(|p| p.retry_at = Moment::NEVER);
        match self.start_session(d).await {
            Ok(s) => {
                self.retry = FIRST_RETRY;
                let apn = self.apn.clone().unwrap_or_default();
                d.update_data(|p| {
                    p.state = "connected".into();
                    p.interface = LINK.into();
                    p.apn = apn;
                    p.address = format!("{}/{}", s.address, s.prefix);
                    p.dns = s.dns.iter().map(ToString::to_string).collect();
                    p.mtu = s.mtu.unwrap_or(0);
                    p.since = Moment::now();
                });
                self.dns = s.dns;
                self.dns_default = None;
                if let Ok(index) = netlink::index(LINK)
                    && let Err(e) = resolved::set_link(d.bus.connection(), index, &self.dns).await
                {
                    log(format!("cellular DNS: {e}"));
                }
                self.follow_routes(d).await;
            }
            Err(e) => {
                log(format!("data session: {e}"));
                let apn = self.apn.clone().unwrap_or_default();
                d.update_data(|p| {
                    p.apn = apn;
                    p.last_failure = (format!("Could not start: {e}"), Moment::now());
                });
                self.end_session().await;
                self.schedule_retry(d).await;
            }
        }
    }

    /// Starts a session; returns the settings the network gave it, with the
    /// MTU as set on the link.
    async fn start_session(&mut self, d: &Daemon<'_>) -> Result<Session, String> {
        let cfg = &d.device.data;
        self.open_port(d).await?;
        let apn = match &self.apn {
            Some(apn) => apn.clone(),
            None => {
                let apn = self.pick_apn().await;
                log(format!("APN {apn:?}"));
                self.apn.insert(apn).clone()
            }
        };

        let net = |e: std::io::Error| format!("{LINK}: {e}");
        // The link is dmail's alone: whatever is left of it is stale.
        self.drop_link();
        self.netlink
            .add_rmnet(
                &cfg.ipa_netdev,
                LINK,
                MUX_ID.into(),
                netlink::rmnet_flags(self.qmap),
            )
            .map_err(net)?;

        data::bind_mux(&self.m.wds, self.endpoint, MUX_ID)
            .await
            .map_err(qmi_error("binding the mux"))?;
        data::bind_subscription(&self.m.wds, data::SUBSCRIPTION_PRIMARY)
            .await
            .map_err(qmi_error("binding the subscription"))?;
        // IPv4 first; an IPv6-only network refuses it, and then IPv6.
        let mut handle = None;
        for family in [data::IPV4, data::IPV6] {
            data::prefer(&self.m.wds, family)
                .await
                .map_err(qmi_error("IP family"))?;
            let started = data::start_family(&self.m.wds, &apn, family)
                .await
                .map_err(qmi_error("starting"))?;
            match started {
                (Ok(h), _) => {
                    self.family = family;
                    handle = Some(h);
                    break;
                }
                (Err(_), why) if family == data::IPV4 && why.ipv4_disallowed() => {
                    log(format!("data session: {why}; trying IPv6"));
                }
                (Err(e), why) => return Err(format!("refused: {e}, {why:?}")),
            }
        }
        self.session = handle;
        let mut s = if self.family == data::IPV6 {
            let s = data::settings6(&self.m.wds)
                .await
                .map_err(qmi_error("settings"))?;
            Session {
                address: s.address.into(),
                prefix: s.prefix,
                dns: s.dns.into_iter().map(Into::into).collect(),
                mtu: s.mtu,
            }
        } else {
            let s = data::settings(&self.m.wds)
                .await
                .map_err(qmi_error("settings"))?;
            Session {
                address: s.address.into(),
                prefix: s.prefix,
                dns: s.dns.into_iter().map(Into::into).collect(),
                mtu: s.mtu,
            }
        };
        let mtu = s.mtu.unwrap_or(cfg.mtu_max).min(cfg.mtu_max);
        s.mtu = Some(mtu);
        self.netlink.set_up(LINK, Some(mtu)).map_err(net)?;
        match s.address {
            IpAddr::V4(a) => {
                self.netlink.add_address(LINK, a, s.prefix).map_err(net)?;
                self.netlink
                    .add_default_route(LINK, ROUTE_METRIC)
                    .map_err(net)?;
            }
            IpAddr::V6(a) => {
                self.netlink.add_address6(LINK, a, s.prefix).map_err(net)?;
                self.netlink
                    .add_default_route6(LINK, ROUTE_METRIC)
                    .map_err(net)?;
            }
        }
        let dns: Vec<_> = s.dns.iter().map(ToString::to_string).collect();
        log(format!(
            "data session up on {apn:?}, mtu {mtu}, dns {}",
            dns.join(" ")
        ));
        Ok(s)
    }

    /// Opens and frames the data port, once per modem life; the data session
    /// and VoLTE both run on it.
    async fn open_port(&mut self, d: &Daemon<'_>) -> Result<(), String> {
        if self.port_ready {
            return Ok(());
        }
        let cfg = &d.device.data;
        data::open_port(&self.m.dpm, self.endpoint, cfg.dpm.rx, cfg.dpm.tx)
            .await
            .map_err(qmi_error("data port"))?;
        data::set_format(
            &self.m.wda,
            self.endpoint,
            self.qmap,
            cfg.dl_datagrams,
            cfg.dl_datagram_size,
        )
        .await
        .map_err(qmi_error("data format"))?;
        self.netlink
            .set_up(&cfg.ipa_netdev, None)
            .map_err(|e| format!("{}: {e}", cfg.ipa_netdev))?;
        self.port_ready = true;
        Ok(())
    }

    /// Tells resolved whether every lookup goes to the carrier's DNS: only
    /// while the session's default route is the best one, so lookups on
    /// Wi-Fi never wake the modem.
    async fn follow_routes(&mut self, d: &Daemon<'_>) {
        if self.session.is_none() || self.dns.is_empty() {
            return;
        }
        let Ok(index) = netlink::index(LINK) else {
            return;
        };
        let family = if self.family == data::IPV6 {
            libc::AF_INET6
        } else {
            libc::AF_INET
        };
        let routes = match self.netlink.default_routes_of(family) {
            Ok(routes) => routes,
            Err(e) => return log(format!("reading routes: {e}")),
        };
        let ours = routes.iter().find(|&&(oif, _)| oif == index);
        let best = ours.is_some_and(|&(_, metric)| {
            routes
                .iter()
                .all(|&(oif, other)| oif == index || other > metric)
        });
        if self.dns_default == Some(best) {
            return;
        }
        match resolved::set_default_route(d.bus.connection(), index, best).await {
            Ok(()) => {
                let lookups = if best { "every lookup" } else { "no lookups" };
                log(format!("cellular DNS: {lookups}"));
                self.dns_default = Some(best);
            }
            Err(e) => log(format!("cellular DNS: {e}")),
        }
    }

    /// The device's override, else the provider database for the SIM's home
    /// network and provider name, else the modem's default.
    async fn pick_apn(&self) -> String {
        match config::apn_override(Path::new(config::APN_FILE)) {
            Ok(Some(apn)) => return apn,
            Ok(None) => {}
            Err(e) => log(e),
        }
        let spn = match sim::service_provider_name(&self.m.uim).await {
            Ok(spn) => spn,
            Err(e) => {
                log(format!("SIM provider name: {e}"));
                None
            }
        };
        match network::home_network(&self.main.nas).await {
            Ok(Some((mcc, mnc))) => {
                log(format!("home network {mcc} {mnc}, SIM provider {spn:?}"));
                apn::lookup(mcc, mnc, spn.as_deref()).unwrap_or_default()
            }
            Ok(None) => String::new(),
            Err(e) => {
                log(format!("home network: {e}"));
                String::new()
            }
        }
    }

    /// Stops the session, if there is one, and removes the link.
    async fn end_session(&mut self) {
        self.retry_at = None;
        self.dns.clear();
        self.dns_default = None;
        if let Some(handle) = self.session.take()
            && let Err(e) = data::stop(&self.m.wds, handle).await
        {
            log(format!("stopping the data session: {e}"));
        }
        self.drop_link();
    }

    fn drop_link(&self) {
        if netlink::index(LINK).is_ok()
            && let Err(e) = self.netlink.delete_link(LINK)
        {
            log(format!("removing {LINK}: {e}"));
        }
    }

    /// Answers first: what follows an unlock or the toggle can take as long
    /// as starting a session.
    async fn on_command(&mut self, d: &mut Daemon<'_>, command: Command) {
        match command {
            Command::UnlockPin(slot, pin, reply) => {
                let Some(line) = self.line_at(slot) else {
                    let _ = reply.try_send(Err(not_used(slot)));
                    return;
                };
                let sub = line.sub;
                let result = line.unlock(pin).await;
                let unlocked = result.is_ok();
                let _ = reply.try_send(result);
                if unlocked {
                    self.sim_ready(d, sub).await;
                } else {
                    line.publish(d);
                }
            }
            Command::SetData(enabled, reply) => {
                d.settings.data_enabled = enabled;
                d.save(config::DATA_ENABLED, enabled.into());
                let _ = reply.try_send(Ok(()));
                if enabled {
                    self.refused = false;
                    self.retry = FIRST_RETRY;
                    self.connect(d).await;
                } else {
                    self.end_session().await;
                    d.publish_data("off");
                }
            }
            Command::Reconnect(reply) => {
                if !d.settings.data_enabled {
                    let _ = reply.try_send(Err(Error::NotReady("mobile data is off".into())));
                    return;
                }
                let _ = reply.try_send(Ok(()));
                log("reconnecting mobile data, as asked");
                self.end_session().await;
                self.refused = false;
                self.retry = FIRST_RETRY;
                self.connect(d).await;
            }
            Command::SetRadioPower(powered, reply) => {
                let done = self.set_radio_power(d, powered).await;
                let changed_on = powered && done.is_ok();
                let _ = reply.try_send(done);
                if changed_on {
                    self.refresh_networks(d).await;
                    self.connect(d).await;
                }
            }
            Command::SetPreferredMode(mode, reply) => {
                let Some(parsed) = network::PreferredMode::parse(&mode) else {
                    let _ = reply.try_send(Err(Error::InvalidArgs("invalid mode".into())));
                    return;
                };
                if self.main.props.preferred_mode.is_empty() {
                    let _ = reply.try_send(Err(Error::NotSupported("this modem has no 5G".into())));
                    return;
                }
                if !self.calls.is_empty() {
                    let _ = reply.try_send(Err(Error::NotReady("a call is on".into())));
                    return;
                }
                match network::set_mode_preference(&self.main.nas, parsed).await {
                    Ok(mask) => {
                        log(format!(
                            "preferred mode set to {} (0x{mask:04x})",
                            parsed.as_str()
                        ));
                        d.settings.preferred_mode = parsed.code();
                        d.save(config::PREFERRED_MODE, parsed.code());
                        self.main.props.preferred_mode = parsed.as_str().into();
                        self.main.publish(d);
                        let _ = reply.try_send(Ok(()));
                        self.refresh_network(d, Subscription::First).await;
                    }
                    Err(e) => {
                        let _ =
                            reply.try_send(Err(Error::Failed(format!("the modem refused: {e}"))));
                    }
                }
            }
            Command::RestartRadio(reply) => {
                if !d.settings.radio_enabled {
                    let _ = reply.try_send(Err(Error::NotReady("the radio is off".into())));
                    return;
                }
                if !self.calls.is_empty() {
                    let _ = reply.try_send(Err(Error::NotReady("a call is on".into())));
                    return;
                }
                let done = self.restart_radio().await;
                let restarted = done.is_ok();
                let _ = reply.try_send(done);
                if restarted {
                    self.refresh_networks(d).await;
                    self.connect(d).await;
                }
            }
            // The life loop ends the life for it.
            Command::Restart(reply) => {
                let _ = reply.try_send(Err(Error::Failed("not here".into())));
            }
            Command::SetSimSlot(slot, reply) => {
                let done = self.choose_main(d, slot).await;
                let chosen = done.is_ok();
                let _ = reply.try_send(done);
                if chosen {
                    self.rearrange_now(d).await;
                }
            }
            Command::SetSimEnabled(slot, enabled, reply) => {
                let done = self.choose_used(d, slot, enabled).await;
                let chosen = done.is_ok();
                let _ = reply.try_send(done);
                if chosen {
                    self.rearrange_now(d).await;
                }
            }
            Command::SetCallSlot(slot, reply) => d.set_call_slot(slot, reply),
            Command::SetMessageSlot(slot, reply) => d.set_message_slot(slot, reply),
            Command::SetDeliveryReports(enabled, reply) => {
                d.set_delivery_reports(enabled, reply).await;
            }
            Command::Dial(slot, number, reply) => {
                let done = match self.line_at(slot) {
                    Some(line) => voice::dial(&line.voice, &number)
                        .await
                        .map(|id| line.sub.call_id(id))
                        .map_err(call_error),
                    None => Err(not_used(slot)),
                };
                let _ = reply.try_send(done);
            }
            Command::Answer(id, reply) => {
                let done = match self.call_line(id) {
                    Ok((voice, id)) => voice::answer(&voice, id).await.map_err(call_error),
                    Err(e) => Err(e),
                };
                let _ = reply.try_send(done);
            }
            Command::Hangup(id, reply) => {
                // Marked first: the call's end can come in before the reply.
                let ringing = |t: &&mut Tracked| {
                    t.call.id == id
                        && matches!(t.call.state, voice::State::Incoming | voice::State::Waiting)
                };
                let declined = match self.calls.iter_mut().find(ringing) {
                    Some(t) => {
                        t.declined = true;
                        true
                    }
                    None => false,
                };
                let done = match self.call_line(id) {
                    Ok((voice, id)) => voice::end(&voice, id).await.map_err(call_error),
                    Err(e) => Err(e),
                };
                if declined
                    && done.is_err()
                    && let Some(t) = self.calls.iter_mut().find(|t| t.call.id == id)
                {
                    t.declined = false;
                }
                let _ = reply.try_send(done);
            }
            Command::LocationStart(name, reply) => {
                let added = d.location.insert(name.clone());
                let started = self.update_gnss(d).await;
                if started.is_err() && added {
                    d.location.remove(&name);
                }
                let _ = reply.try_send(started);
            }
            Command::LocationStop(name, reply) => {
                d.location.remove(&name);
                let _ = reply.try_send(self.update_gnss(d).await);
            }
            Command::NameLost(name) => {
                if d.location.remove(&name)
                    && let Err(e) = self.update_gnss(d).await
                {
                    log(format!("location: {e:?}"));
                }
            }
            Command::Contacts(request) => {
                let second = self
                    .second
                    .as_ref()
                    .and_then(|line| line.phonebook.as_ref());
                phonebook::route(d.ex, self.main.phonebook.as_ref(), second, request);
            }
            // This modem fetches no MMS.
            Command::Unlocked => {}
            Command::Hold(id, hold, reply) => {
                // The modem holds and takes back among one SIM's calls.
                let (sub, _) = Subscription::of_call(id);
                let states: Vec<_> = self
                    .calls
                    .iter()
                    .filter(|t| Subscription::of_call(t.call.id).0 == sub)
                    .map(|t| (t.call.id, t.call.state))
                    .collect();
                let done = match (
                    voice::can_switch_hold(&states, id, hold),
                    self.call_line(id),
                ) {
                    (Ok(()), Ok((voice, _))) => {
                        voice::switch_hold(&voice).await.map_err(call_error)
                    }
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
                let _ = reply.try_send(done);
            }
            Command::SendDtmf(id, digits, reply) => {
                let (voice, id) = match self.call_line(id) {
                    Ok(call) => call,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                d.ex.spawn(async move {
                    let done = voice::dtmf(&voice, id, &digits).await;
                    let _ = reply.try_send(done.map_err(call_error));
                })
                .detach();
            }
            Command::Send(id) => {
                let message = d.store.lock().unwrap().outgoing(id);
                let message = match message {
                    Ok(Some(message)) => message,
                    Ok(None) => return,
                    Err(e) => {
                        log(format!("SMS {id}: {e}"));
                        return fail_send(&d.bus, &d.store, id).await;
                    }
                };
                let ims = self.ims == Registration::Registered;
                // Its SIM went since it was written: never out on another.
                let Some(line) = self.line_at(message.slot) else {
                    log(format!("SMS {id} not sent: {:?}", not_used(message.slot)));
                    return fail_send(&d.bus, &d.store, id).await;
                };
                let report = d.settings.delivery_reports;
                // The second SIM has no IMS.
                let ims_first = ims && line.sub == Subscription::First;
                let wms = line.wms.clone();
                let (bus, store) = (d.bus.clone(), d.store.clone());
                let task = send(bus, store, wms, id, message, report, ims_first);
                d.ex.spawn(task).detach();
            }
        }
    }

    /// Turns the cellular radio off (LPM) or online.
    async fn set_radio_power(&mut self, d: &mut Daemon<'_>, powered: bool) -> Result<(), Error> {
        let failed = |e: qmi::Error| Error::Failed(format!("the modem refused: {e}"));
        if !powered {
            log("turning cellular radio off");
            self.end_session().await;
            d.publish_data("off");
            modem::set_low_power(&self.m.dms).await.map_err(failed)?;
            d.settings.radio_enabled = false;
            d.save(config::RADIO_ENABLED, 0);
            self.main.props.ims = "off".into();
            self.ims = Registration::Off;
            self.refresh_networks(d).await;
        } else {
            log("turning cellular radio on");
            modem::set_online(&self.m.dms).await.map_err(failed)?;
            d.settings.radio_enabled = true;
            d.save(config::RADIO_ENABLED, 1);
            self.main.props.radio_powered = true;
            self.refused = false;
            self.retry = FIRST_RETRY;
            self.main.publish(d);
        }
        Ok(())
    }

    /// Radio off and on: the modem registers anew and asks for packet
    /// service again, even after a refusal (DESIGN.md, Open, 1). Publishes
    /// nothing: the caller answers first.
    async fn restart_radio(&mut self) -> Result<(), Error> {
        log("restarting the radio, as asked");
        let failed = |e: qmi::Error| Error::Failed(format!("the modem refused: {e}"));
        self.end_session().await;
        modem::set_low_power(&self.m.dms).await.map_err(failed)?;
        Timer::after(RADIO_OFF).await;
        modem::set_online(&self.m.dms).await.map_err(failed)?;
        self.refused = false;
        self.retry = FIRST_RETRY;
        Ok(())
    }

    async fn on_wms(&mut self, d: &Daemon<'_>, sub: Subscription, msg: Message) {
        if msg.id != wms::EVENT_REPORT {
            return;
        }
        let Some(line) = self.line(sub) else {
            return;
        };
        let slot = line.props.sim_slot;
        for incoming in wms::parse_event(&msg) {
            match incoming {
                wms::Incoming::Transferred {
                    ack,
                    transaction,
                    format,
                    tpdu,
                    on_ims,
                } => {
                    // Stored before the ack: if dmail dies in between, the
                    // network sends it again and the store ignores the copy.
                    if format == FORMAT_GW_PP {
                        receive(&d.bus, &d.store, slot, &tpdu, true);
                    } else {
                        log(format!("ignoring an SMS in format {format}"));
                    }
                    if ack && let Err(e) = wms::ack(&line.wms, transaction, on_ims).await {
                        log(format!("SMS ack: {e}"));
                    }
                }
                wms::Incoming::Stored { storage, index } => {
                    let id = (storage, index);
                    read_stored(&d.bus, &d.store, &line.wms, slot, id, true).await;
                }
            }
        }
    }
}

/// Reads one message the modem stored, by its storage and index. It stays
/// where it is: the store ignores a PDU it already has.
async fn read_stored(
    bus: &Bus,
    store: &Mutex<Store>,
    wms: &Client,
    slot: u8,
    (storage, index): (u8, u32),
    announce: bool,
) {
    match wms::raw_read(wms, storage, index).await {
        Ok((_, raw)) => match pdu::skip_smsc(&raw) {
            Ok(tpdu) => receive(bus, store, slot, tpdu, announce),
            Err(e) => log(format!("stored SMS {storage}/{index}: {e}")),
        },
        Err(e) => log(format!("reading stored SMS {storage}/{index}: {e}")),
    }
}

/// Takes in what the SIM in `slot` and the modem stored while dmail was not
/// listening, without announcing it.
async fn import_stored(bus: Bus, store: Arc<Mutex<Store>>, wms: Rc<Client>, slot: u8) {
    let client = &*wms;
    for storage in [0, 1] {
        // The SIM's storage answers a while after the SIM opens.
        let list = move || async move {
            wms::list(client, storage)
                .await
                .map_err(|e| ("listing stored SMS", e))
        };
        match when_ready(list).await {
            Ok(indexes) => {
                for index in indexes {
                    read_stored(&bus, &store, client, slot, (storage, index), false).await;
                }
            }
            Err((step, e)) => log(format!("{step} in {storage}: {e}")),
        }
    }
}

/// Decodes and stores one TPDU received on the SIM in `slot`: a message,
/// announcing finished ones, or a status report.
pub(crate) fn receive(bus: &Bus, store: &Mutex<Store>, slot: u8, tpdu: &[u8], announce: bool) {
    let m = match pdu::decode(tpdu) {
        Ok(pdu::Tpdu::Deliver(m)) => m,
        Ok(pdu::Tpdu::StatusReport(r)) => return settle(bus, store, slot, &r),
        Ok(pdu::Tpdu::PortData(p)) => {
            return port_data(&mut store.lock().unwrap(), tpdu, &p, now());
        }
        Err(e) => {
            log(format!("undecodable SMS: {e}"));
            return;
        }
    };
    let now = now();
    let done = {
        let mut store = store.lock().unwrap();
        store.receive(tpdu, &m, slot, now).and_then(|done| {
            let stale = store.flush_stale_parts(now)?;
            Ok(done.into_iter().chain(stale).collect::<Vec<_>>())
        })
    };
    match done {
        Ok(messages) if announce => {
            for (id, peer) in messages {
                bus.message_received(id, &peer);
            }
        }
        Ok(_) => {}
        Err(e) => log(format!("storing an SMS: {e}")),
    }
}

/// How long a notice with no expiry of its own waits: a week, as MMSCs
/// commonly keep messages.
const MMS_EXPIRY: i64 = 7 * 24 * 60 * 60;

/// 8-bit data to an application port. A WAP push of an MMS notice is kept
/// until the message is fetched (on a SIT modem; see sit::life). A push
/// split over several SMS waits in the store for its other parts: the SMS
/// are acked as they come, so a part held only in memory would be lost.
/// Every backend sends its port data here, as does the unlock with what came
/// while the phone was locked (`now` is when it came).
pub(crate) fn port_data(store: &mut Store, tpdu: &[u8], p: &pdu::PortData, now: i64) {
    use crate::mms::{self, pdu::Expiry};
    if p.port != mms::WAP_PUSH_PORT {
        return log(format!(
            "SMS data for port {}, {} octets: not read",
            p.port,
            p.data.len()
        ));
    }
    let joined;
    let data = match p.part {
        None => &p.data,
        Some(part) => match store.port_part(tpdu, p, part, now) {
            Ok(Some(data)) => {
                joined = data;
                &joined
            }
            Ok(None) => {
                return log(format!(
                    "WAP push part {} of {}: kept",
                    part.sequence, part.total
                ));
            }
            Err(e) => return log(format!("storing a WAP push part: {e}")),
        },
    };
    let push = match mms::wsp::push(data) {
        Ok(push) => push,
        Err(e) => return log(format!("WAP push: {e}")),
    };
    if push.content_type.media != "application/vnd.wap.mms-message" {
        return log(format!("WAP push of {}: not read", push.content_type.media));
    }
    let n = match mms::pdu::notification(push.body) {
        Ok(Some(n)) => n,
        Ok(None) => return log("MMS push other than a notice: not read"),
        Err(e) => return log(format!("MMS notice: {e}")),
    };
    let expires = match n.expiry {
        Some(Expiry::At(t)) => t,
        Some(Expiry::After(s)) => now.saturating_add(s.min(i64::MAX as u64) as i64),
        None => now + MMS_EXPIRY,
    };
    let sender = n.from.as_deref().unwrap_or(&p.sender);
    let kept = store.mms_notice(&n.transaction_id, &n.location, sender, n.size, now, expires);
    match kept {
        Ok(true) => log(format!(
            "MMS notice: {} octets to fetch",
            n.size.unwrap_or(0)
        )),
        Ok(false) => log("MMS notice again: known"),
        Err(e) => log(format!("storing an MMS notice: {e}")),
    }
}

/// Settles a sent message's state once every part has its report.
fn settle(bus: &Bus, store: &Mutex<Store>, slot: u8, r: &pdu::StatusReport) {
    log(format!(
        "status report for reference {}: status {:#04x}",
        r.reference, r.status
    ));
    let Some(outcome) = r.outcome() else {
        return;
    };
    let settled = store
        .lock()
        .unwrap()
        .report(&r.recipient, r.reference, outcome, slot);
    match settled {
        Ok(Some((id, state))) => {
            bus.message_changed(id, &state);
        }
        Ok(None) => {}
        Err(e) => log(format!("storing a status report: {e}")),
    }
}

/// Sends a stored outgoing message, part by part; with `report`, every part
/// asks for a status report, and with `ims_first` goes on IMS first.
async fn send(
    bus: Bus,
    store: Arc<Mutex<Store>>,
    wms: Rc<Client>,
    id: u64,
    message: Outgoing,
    report: bool,
    ims_first: bool,
) {
    let reference = (now() & 0xff) as u8;
    let parts = pdu::encode_submit(&message.peer, &message.text, reference, report)
        .map_err(|e| e.to_string());
    let sent = match parts {
        Ok(parts) => send_parts(&store, &wms, id, &parts, report, ims_first).await,
        Err(e) => Err(e),
    };
    let state = match sent {
        Ok(()) => "sent",
        Err(e) => {
            log(format!("SMS {id} not sent: {e}"));
            "failed"
        }
    };
    if let Err(e) = store.lock().unwrap().set_state(id, state) {
        log(format!("SMS {id}: {e}"));
    }
    bus.message_changed(id, state);
}

/// Sends the parts in order. A part asking for a report is recorded as soon
/// as it is out, before its report can arrive.
async fn send_parts(
    store: &Mutex<Store>,
    wms: &Client,
    id: u64,
    parts: &[Vec<u8>],
    report: bool,
    ims_first: bool,
) -> Result<(), String> {
    for part in parts {
        match wms::raw_send(wms, part, ims_first).await {
            Ok((Ok(reference), _)) => {
                if report && let Err(e) = store.lock().unwrap().await_report(id, reference) {
                    log(format!("SMS {id}: {e}"));
                }
            }
            Ok((Err(e), cause)) => return Err(format!("{e}, cause {cause:?}")),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

impl Life {
    /// Looks for the modem's GNSS engine. Some modems register it only after
    /// the services dmail waits for: then it is taken when it comes.
    async fn find_gnss(&mut self, d: &Daemon<'_>) {
        let lookup = match Lookup::new(service::LOC).await {
            Ok(lookup) => lookup,
            Err(e) => {
                log(format!("location: QRTR lookup: {e}"));
                return;
            }
        };
        match lookup.listed().await {
            Ok(Some(s)) => self.gnss_up(d, s.addr).await,
            Ok(None) => {
                log("location: the modem lists no GNSS engine yet");
                d.bus
                    .update_location(|p| *p = LocationProps::with_state("unavailable"));
                let task = watch_gnss(d.ex, lookup, self.events.clone());
                self._tasks.push(task);
            }
            Err(e) => log(format!("location: QRTR lookup: {e}")),
        }
    }

    /// Takes the GNSS engine. With nobody wanting location it makes sure the
    /// engine is locked, as it would be after a stop.
    async fn gnss_up(&mut self, d: &Daemon<'_>, addr: Addr) {
        self.gnss = Some(Gnss {
            addr,
            session: None,
            status: None,
            satellites: Vec::new(),
            used: Vec::new(),
            xtra: None,
            xtra_failed: Rc::default(),
            hint: None,
            place: None,
        });
        d.bus
            .update_location(|p| *p = LocationProps::with_state("off"));
        if d.location.is_empty() {
            lock_gnss(addr, true).await;
        } else if let Err(e) = self.update_gnss(d).await {
            log(format!("location: {e:?}"));
        }
    }

    /// Runs the GNSS session while anyone wants location, and only then.
    async fn update_gnss(&mut self, d: &Daemon<'_>) -> Result<(), Error> {
        let wanted = !d.location.is_empty();
        let Some(g) = &mut self.gnss else {
            if wanted {
                return Err(Error::NotSupported("the modem has no GNSS engine".into()));
            }
            return Ok(());
        };
        match (wanted, g.session.is_some()) {
            (true, false) => {
                let session = start_gnss(d.ex, g.addr, self.events.clone())
                    .await
                    .map_err(|e| {
                        log(format!("location: {e}"));
                        Error::Failed(e)
                    })?;
                g.session = Some(session);
                g.status = None;
                g.satellites.clear();
                g.used.clear();
                g.hint = None;
                log("location: engine on");
                g.refresh_xtra(d);
                d.bus
                    .update_location(|p| *p = LocationProps::with_state("searching"));
            }
            (false, true) => {
                self.stop_gnss().await;
                d.bus
                    .update_location(|p| *p = LocationProps::with_state("off"));
            }
            _ => {}
        }
        Ok(())
    }

    /// Ends the session, if one runs, and locks the engine again.
    async fn stop_gnss(&mut self) {
        let Some(g) = &mut self.gnss else {
            return;
        };
        let Some((session, task)) = g.session.take() else {
            return;
        };
        drop(task);
        if let Err(e) = location::stop(&session, GNSS_SESSION).await {
            log(format!("location: stopping the session: {e}"));
            // Closing the client ends a session that failed to stop.
            drop(session);
        }
        // After a successful STOP, keep the port for final session and
        // engine state indications while the control client locks the engine.
        lock_gnss(g.addr, false).await;
        log("location: engine off");
    }

    async fn on_gnss(&mut self, d: &Daemon<'_>, msg: Message) {
        let second = self.second.as_ref().and_then(|line| line.mcc);
        let mcc = self.main.mcc.or(second);
        let Some(g) = &mut self.gnss else {
            return;
        };
        match msg.id {
            location::POSITION_REPORT => {
                let Some(r) = location::parse_report(&msg) else {
                    return;
                };
                if g.status != Some(r.status) {
                    log(format!("location: {}", location::status_name(r.status)));
                    g.status = Some(r.status);
                }
                d.nmea.send(&r);
                g.guide(d, &r, mcc);
                if let Some(fix) = bus_fix(&r) {
                    g.keep_place(d, &fix);
                    g.used = r.used_signals;
                    let satellites = bus_satellites(&g.satellites, &g.used);
                    d.bus.update_location(|p| {
                        p.state = "fixed".into();
                        p.fix = Some(fix);
                        p.satellites_used = r.used;
                        p.satellites = satellites;
                    });
                }
            }
            location::SATELLITES => {
                if let Some(satellites) = location::parse_satellites(&msg) {
                    g.satellites = satellites;
                    let tracked = location::tracked(&g.satellites);
                    let satellites = bus_satellites(&g.satellites, &g.used);
                    d.bus.update_location(|p| {
                        p.satellites_tracked = tracked;
                        p.satellites = satellites;
                    });
                }
            }
            location::XTRA_WANTED => {
                log("location: the engine asks for predicted orbits");
                g.refresh_xtra(d);
            }
            location::INJECT_TIME_WANTED => {
                let ctl = match Client::new(g.addr) {
                    Ok(ctl) => ctl,
                    Err(e) => return log(format!("location: QMI client: {e}")),
                };
                match location::inject_time(&ctl).await {
                    Ok(true) => log("location: gave the engine the time it asked for"),
                    Ok(false) => {}
                    Err(e) => log(format!("location: injecting time: {e}")),
                }
            }
            _ => {}
        }
    }
}

/// A position report as Location1 publishes it, if it is a fix.
pub(crate) fn bus_fix(r: &location::Report) -> Option<bus::Fix> {
    if !r.is_fix() {
        return None;
    }
    let wide = |v: Option<f32>| v.map(f64::from);
    Some(bus::Fix {
        latitude: r.latitude?,
        longitude: r.longitude?,
        accuracy: wide(r.accuracy).map_or(f64::NAN, |a| a * to_68(r.confidence)),
        vertical_accuracy: wide(r.vertical_accuracy),
        speed_accuracy: wide(r.speed_accuracy),
        heading_accuracy: wide(r.heading_accuracy),
        altitude: wide(r.altitude),
        speed: wide(r.speed),
        heading: wide(r.heading),
        time: r.time_ms.map_or_else(|| now() * 1000, |t| t as i64),
    })
}

/// What turns a horizontal radius of `confidence` percent into the radius
/// of 68%, for a circular normal error: r(p) grows as sqrt(-ln(1 - p)).
fn to_68(confidence: Option<u8>) -> f64 {
    confidence.map_or(1.0, |c| {
        let c = f64::from(c) / 100.0;
        ((1.0f64 - 0.68).ln() / (1.0 - c).ln()).sqrt()
    })
}

/// The satellite report as Location1 lists it, each signal marked used
/// when the last fix used it. A used list without signals marks every
/// signal of the satellite.
fn bus_satellites(list: &[location::Satellite], used: &[(u16, u64)]) -> Vec<bus::Satellite> {
    list.iter()
        .filter_map(|s| {
            let system = location::system_name(s.system)?;
            let band = location::signal(s);
            let wide = |v: Option<f32>| v.map(f64::from);
            Some(bus::Satellite {
                system,
                number: location::number(s)?,
                band: band.map_or("", |b| b.0),
                frequency: band.map(|b| b.1),
                cn0: wide(s.cn0),
                elevation: wide(s.elevation),
                azimuth: wide(s.azimuth),
                tracked: s.tracked,
                used: used.iter().any(|&(id, signals)| {
                    id == location::used_id(s) && (signals == 0 || signals & s.signal != 0)
                }),
                ephemeris: s.ephemeris,
                almanac: s.almanac,
            })
        })
        .collect()
}

/// Unlocks the engine and starts a session that reports every second. Its
/// reports come as `Event::Gnss`.
async fn start_gnss(
    ex: &LocalExecutor<'static>,
    addr: Addr,
    tx: Sender<Event>,
) -> Result<(Rc<Client>, Task<()>), String> {
    let ctl = Client::new(addr).map_err(|e| format!("QMI client: {e}"))?;
    location::set_engine_lock(&ctl, location::LOCK_NONE)
        .await
        .map_err(qmi_error("unlocking the engine"))?;
    let started = async {
        let session = Rc::new(Client::new(addr).map_err(|e| format!("QMI client: {e}"))?);
        let client = location::register(&session)
            .await
            .map_err(|e| format!("registering for reports: {e}"))?;
        log(format!("location: registered as the {client} client"));
        if let Err(e) = location::set_standalone(&session).await {
            log(format!("location: asking for standalone positions: {e}"));
        }
        match location::inject_time(&ctl).await {
            Ok(true) => log("location: gave the engine the time"),
            Ok(false) => log("location: the clock is not synchronized, no time for the engine"),
            Err(e) => log(format!("location: injecting time: {e}")),
        }
        location::start(&session, GNSS_SESSION)
            .await
            .map_err(|e| format!("starting the session: {e}"))?;
        Ok::<_, String>(session)
    };
    let session = match started.await {
        Ok(session) => session,
        Err(e) => {
            lock_gnss(addr, false).await;
            return Err(e);
        }
    };
    let task = forward_gnss(ex, session.clone(), tx);
    Ok((session, task))
}

/// Locks the engine: nobody may start a session. `if_needed` asks first and
/// leaves an engine that is already locked alone.
async fn lock_gnss(addr: Addr, if_needed: bool) {
    let locked = async {
        let ctl = Client::new(addr)?;
        if if_needed && location::engine_lock(&ctl).await? == location::LOCK_ALL {
            return Ok(false);
        }
        location::set_engine_lock(&ctl, location::LOCK_ALL).await?;
        Ok::<_, qmi::Error>(true)
    };
    match locked.await {
        Ok(true) if if_needed => log("location: locked the engine, which was left unlocked"),
        Ok(_) => {}
        Err(e) => log(format!("location: locking the engine: {e}")),
    }
}

/// Reports the GNSS engine once the modem registers it.
fn watch_gnss(ex: &LocalExecutor<'static>, lookup: Lookup, tx: Sender<Event>) -> Task<()> {
    ex.spawn(async move {
        loop {
            match lookup.next().await {
                Ok(QrtrEvent::Up(s)) => {
                    log("location: the modem registered its GNSS engine");
                    let _ = tx.send(Event::GnssUp(s.addr)).await;
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    log(format!("location: QRTR lookup: {e}"));
                    return;
                }
            }
        }
    })
}

/// Passes the session's reports on. Its socket failing ends only the
/// reports: the modem going away is noticed on the name service.
fn forward_gnss(ex: &LocalExecutor<'static>, client: Rc<Client>, tx: Sender<Event>) -> Task<()> {
    ex.spawn(async move {
        loop {
            match client.indication().await {
                Ok(msg) => {
                    if tx.send(Event::Gnss(msg)).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    log(format!("location: QMI socket: {e}"));
                    return;
                }
            }
        }
    })
}

/// A running session's settings, either family.
struct Session {
    address: IpAddr,
    prefix: u8,
    dns: Vec<IpAddr>,
    mtu: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_accuracy_becomes_68_percent() {
        // The 12R's 39%: one standard deviation of a circular error.
        assert!((to_68(Some(39)) - 1.518).abs() < 1e-3);
        assert!((to_68(Some(68)) - 1.0).abs() < 1e-9);
        assert_eq!(to_68(None), 1.0);
    }

    #[test]
    fn arranges_the_sims() {
        let settings = |sim_slot, sim_off| Settings {
            data_enabled: true,
            radio_enabled: true,
            delivery_reports: false,
            sim_slot,
            sim_off,
            call_slot: 0,
            message_slot: 0,
            wifi_location: false,
            preferred_mode: 0,
        };
        // Both SIMs in: the chosen one first, the other beside it.
        assert_eq!(arrange(&[1, 2], &settings(1, 0), true), (1, Some(2)));
        assert_eq!(arrange(&[1, 2], &settings(2, 0), true), (2, Some(1)));
        assert_eq!(arrange(&[1, 2], &settings(1, 0), false), (1, None));
        assert_eq!(arrange(&[1, 2], &settings(1, 2), true), (1, None));
        // One SIM is the main one wherever it is, and comes back to its place
        // when the chosen one does.
        assert_eq!(arrange(&[2], &settings(1, 0), true), (2, None));
        assert_eq!(arrange(&[1], &settings(1, 0), true), (1, None));
        assert_eq!(arrange(&[], &settings(2, 0), true), (2, None));
        // A SIM turned off stays off with the other one out.
        assert_eq!(arrange(&[2], &settings(1, 2), true), (1, None));
    }

    #[test]
    fn finds_the_modem_remoteproc_by_name() {
        let class = std::env::temp_dir().join(format!("dmail-rproc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&class);
        for (dir, name) in [("remoteproc0", "adsp\n"), ("remoteproc1", "modem\n")] {
            std::fs::create_dir_all(class.join(dir)).unwrap();
            std::fs::write(class.join(dir).join("name"), name).unwrap();
        }
        assert_eq!(modem_remoteproc(&class), Some(class.join("remoteproc1")));
        std::fs::write(class.join("remoteproc1").join("name"), "cdsp\n").unwrap();
        assert_eq!(modem_remoteproc(&class), None);
        std::fs::remove_dir_all(&class).unwrap();
        assert_eq!(modem_remoteproc(&class), None);
    }

    #[test]
    fn waits_for_a_crash_until_cancelled() {
        let state = std::env::temp_dir().join(format!("dmail-state-{}", std::process::id()));
        std::fs::write(&state, "crashed\n").unwrap();
        let cancel = Cancel::new().unwrap();
        assert!(wait_crashed(&state, &cancel.0).unwrap());
        // A regular file never reports POLLPRI, so only the cancel ends this.
        std::fs::write(&state, "running\n").unwrap();
        let fd = cancel.0.clone();
        let path = state.clone();
        let waiter = std::thread::spawn(move || wait_crashed(&path, &fd).unwrap());
        drop(cancel);
        assert!(!waiter.join().unwrap());
        std::fs::remove_file(&state).unwrap();
    }
}
