//! One life of a SIT modem: from the port appearing to it going away or
//! dmail stopping. See DESIGN.md, SIT.
//!
//! The order the CP needs: the SIM mapped to logical slot 0, the SIM read,
//! the carrier config picked from it and loaded, then the radio configured
//! and turned on. Everything after that follows indications.

use std::cell::Cell;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_executor::Task;
use async_io::{Async, Timer};
use futures_lite::{StreamExt, future};

use super::calls::{self, Calls};
use super::carrier;
use super::data::{self, Data, Failure};
use super::files::SimFiles;
use super::ims::{Ims, State};
use super::msg::{self, CarrierStatus, Reg, id};
use super::port::{Error as SitError, Port};
use super::sms::{self, Sender};
use crate::bus::{Command, Error, LocationProps, ModemProps, now};
use crate::clock::Moment;
use crate::config::{self, SitConfig};
use crate::daemon::{
    Daemon, End, ONE_SLOT, Tracked, fail_send, log, one_sim, receive, run_setup, update_calls,
};
use crate::mms::fetch;
use crate::netlink::RouteWatch;
use crate::network::Reject;
use crate::phonebook::Phonebook;
use crate::sms::store::MmsNotice;

/// The card can read as absent for a while after the slot map, and its
/// applications take up to about 30 s after a CP boot.
const SIM_WAIT: Duration = Duration::from_secs(45);
/// While waiting, the status is asked again this often, in case the CP does
/// not say when the application turns ready.
const SIM_ASK: Duration = Duration::from_secs(3);
const CARRIER_WAIT: Duration = Duration::from_secs(40);
/// The CP reads the confpack only as SIT requests come in: without them it
/// stops after opening the manifest. Any request will do.
const CARRIER_POKE: Duration = Duration::from_millis(200);
/// Right after its carrier config loads, the CP still refuses packet
/// service: asked too early, it never registers.
const CARRIER_SETTLE: Duration = Duration::from_secs(5);
/// Registration indications come in bursts.
const CHECK_DELAY: Duration = Duration::from_millis(500);
/// How long the radio stays off when it restarts.
const RADIO_OFF: Duration = Duration::from_secs(2);
const ASK: Duration = Duration::from_secs(10);
/// The attach APN's context id.
const ATTACH_CID: u8 = 1;
/// A Dial waits this long for its call to show.
const DIAL_WAIT: Duration = Duration::from_secs(15);
/// The CP places a call before it answers the dial.
const DIAL_ASK: Duration = Duration::from_secs(30);
/// Between DTMF digits: each is one tone of the CP's default length.
const DTMF_GAP: Duration = Duration::from_millis(250);

enum Event {
    Ind(u16, Vec<u8>),
    Gone,
    /// The IPv4 routing table changed.
    Routes,
    Command(Command),
    Stop,
    Timer,
    /// An MMS fetch ended, on its thread.
    Mms(
        MmsNotice,
        std::result::Result<fetch::Fetched, fetch::Failure>,
    ),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sim {
    /// Not read as ready, locked or absent yet.
    Unknown,
    Missing,
    Locked,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for the SIM.
    Sim,
    /// The carrier config was sent: the CP is loading it.
    Carrier,
    /// Loaded; the CP refuses packet service for a moment.
    Settle,
    /// The radio is configured and on.
    Up,
}

/// MMS fetches: how long notices wait while the radio is not up, and the
/// retry delays after a failure.
const MMS_WAIT: Duration = Duration::from_secs(30);
const MMS_FIRST_RETRY: Duration = Duration::from_secs(30);
const MMS_LAST_RETRY: Duration = Duration::from_secs(60 * 60);

/// A request's failure: the port gone ends the life, anything else is the
/// step's own business.
type Result<T> = std::result::Result<T, SitError>;

struct Life {
    port: Rc<Port>,
    cfg: SitConfig,
    phase: Phase,
    sim: Sim,
    started: Instant,
    /// The confpack entry picked for this SIM, such as `us_vzw`.
    carrier: Option<String>,
    deadline: Option<Instant>,
    ask_at: Option<Instant>,
    check_at: Option<Instant>,
    poke_at: Option<Instant>,
    /// The last refusal published, by domain and cause.
    reject: Option<(u8, u8)>,
    /// Registered with packet service attached.
    attached: bool,
    /// The registered network's PLMN, for the APN.
    plmn: Option<String>,
    data: Data,
    /// The MMS call, up while a message is fetched.
    mms: Data,
    /// When to look for MMS notices to fetch; and whether a fetch runs.
    mms_at: Option<Instant>,
    mms_busy: bool,
    /// The life's events, for a fetch's thread to answer on.
    events: async_channel::Sender<Event>,
    ims: Ims,
    /// IMS registered, for the SMS sender.
    ims_up: Rc<Cell<bool>>,
    /// Messages to send: (id, with status reports).
    sms: async_channel::Sender<(u64, bool)>,
    _sender: Task<()>,
    /// The calls as the CP reports them, and as dmail tracks them.
    calls: Calls,
    tracked: Vec<Tracked>,
    /// The CP's half of call audio is on.
    audio_on: bool,
    /// A Dial waiting for its call to show, until then.
    dial: Option<(
        async_channel::Sender<std::result::Result<u8, Error>>,
        Instant,
    )>,
    /// The open SIM's.
    phonebook: Option<Phonebook>,
    _forward: Task<()>,
    _routes: Option<Task<()>>,
}

impl Daemon<'_> {
    /// One life of a SIT modem.
    pub(crate) async fn life_sit(&mut self, cfg: SitConfig) -> std::result::Result<End, String> {
        let mut props = ModemProps {
            last_reject: self.bus.last_reject(),
            ..ModemProps::starting(ONE_SLOT)
        };
        self.publish_modem(&props);
        // Not on this modem: see DESIGN.md, SIT.
        self.bus
            .update_location(|p| *p = LocationProps::with_state("unavailable"));
        self.publish_data("off");
        run_setup(&self.device.modem).await?;
        let path = Path::new("/dev").join(&cfg.port);
        let port = Rc::new(Port::open(&path).map_err(|e| format!("{}: {e}", path.display()))?);
        let data = Data::new().map_err(|e| format!("netlink: {e}"))?;
        let mms = Data::mms().map_err(|e| format!("netlink: {e}"))?;
        let (tx, rx) = async_channel::unbounded();
        let events = tx.clone();
        let routes = match RouteWatch::new() {
            Ok(routes) => {
                let tx = tx.clone();
                Some(self.ex.spawn(async move {
                    while routes.changed().await.is_ok() {
                        if tx.send(Event::Routes).await.is_err() {
                            return;
                        }
                    }
                    log("following routes: stopped");
                }))
            }
            Err(e) => {
                log(format!("following routes: {e}"));
                None
            }
        };
        let forward = {
            let port = port.clone();
            self.ex.spawn(async move {
                loop {
                    let event = match port.indication().await {
                        Ok((id, payload)) => Event::Ind(id, payload),
                        Err(e) => {
                            log(format!("SIT: {e}"));
                            Event::Gone
                        }
                    };
                    let gone = matches!(event, Event::Gone);
                    if tx.send(event).await.is_err() || gone {
                        return;
                    }
                }
            })
        };
        let ims_up = Rc::new(Cell::new(false));
        let (sms, queue) = async_channel::unbounded();
        let sender = Sender::new(
            port.clone(),
            self.bus.clone(),
            self.store.clone(),
            ims_up.clone(),
        );
        let sender = self.ex.spawn(sender.run(queue));
        let mut life = Life {
            port,
            cfg,
            phase: Phase::Sim,
            sim: Sim::Unknown,
            started: Instant::now(),
            carrier: None,
            deadline: None,
            ask_at: None,
            check_at: None,
            poke_at: None,
            reject: None,
            attached: false,
            plmn: None,
            data,
            mms,
            // Notices left from before this life: look once the radio is up.
            mms_at: Some(Instant::now() + MMS_WAIT),
            mms_busy: false,
            events,
            ims: Ims::new(self.device.ims.clone()),
            ims_up,
            sms,
            _sender: sender,
            calls: Calls::default(),
            tracked: Vec::new(),
            audio_on: false,
            dial: None,
            phonebook: None,
            _forward: forward,
            _routes: routes,
        };

        let end = match life.start(self, &mut props).await {
            Ok(()) => loop {
                let commands = &self.commands;
                let signals = &mut self.signals;
                let next = life.next_timer();
                let event = future::or(
                    future::or(async { rx.recv().await.unwrap_or(Event::Gone) }, async {
                        commands.recv().await.map_or(Event::Stop, Event::Command)
                    }),
                    future::or(
                        async {
                            signals.next().await;
                            Event::Stop
                        },
                        async {
                            match next {
                                Some(at) => Timer::at(at).await,
                                None => future::pending::<Instant>().await,
                            };
                            Event::Timer
                        },
                    ),
                );
                let done = match event.await {
                    Event::Ind(id, payload) => life.on_ind(self, &mut props, id, &payload).await,
                    Event::Routes => {
                        life.data.follow_routes(self.bus.connection()).await;
                        Ok(())
                    }
                    Event::Timer => life.on_timer(self, &mut props).await,
                    Event::Mms(notice, result) => life.on_mms(self, notice, result).await,
                    Event::Command(Command::Restart(reply)) => {
                        let _ = reply.try_send(Ok(()));
                        break Ok(End::Restart);
                    }
                    Event::Command(c) => life.on_command(self, &mut props, c).await,
                    Event::Gone => break Ok(End::ModemGone),
                    Event::Stop => break Ok(End::Stop),
                };
                match done {
                    Ok(()) => {}
                    Err(SitError::Gone) => break Ok(End::ModemGone),
                    Err(e) => break Err(e.to_string()),
                }
            },
            Err(SitError::Gone) => Ok(End::ModemGone),
            Err(e) => Err(e.to_string()),
        };
        self.publish_data("off");
        end
    }
}

impl Life {
    async fn ask(&self, id: u16, payload: &[u8]) -> Result<Vec<u8>> {
        self.port.request(id, payload, ASK).await
    }

    /// A step that may fail without ending anything: logged.
    async fn step(&self, what: &str, id: u16, payload: &[u8], timeout: Duration) -> Result<bool> {
        match self.port.request(id, payload, timeout).await {
            Ok(_) => Ok(true),
            Err(SitError::Gone) => Err(SitError::Gone),
            Err(e) => {
                log(format!("{what}: {e}"));
                Ok(false)
            }
        }
    }

    fn next_timer(&self) -> Option<Instant> {
        [
            self.deadline,
            self.ask_at,
            self.check_at,
            self.poke_at,
            self.data.retry_at,
            self.mms_at,
            self.ims.at,
            self.dial.as_ref().map(|(_, at)| *at),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    async fn start(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        // On a cold CP this answers late or not at all, but takes effect.
        self.step(
            "slot mapping",
            id::SET_LOGICAL_TO_PHYSICAL_SLOT_MAPPING,
            &msg::SLOT_MAP,
            ASK,
        )
        .await?;
        self.read_sim(d, props).await
    }

    async fn read_sim(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        let status = match self.ask(id::GET_SIM_STATUS, &[]).await {
            Ok(p) => msg::sim_status(&p),
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(e) => {
                log(format!("SIM status: {e}"));
                None
            }
        };
        let read = match status {
            Some(s) if s.card == msg::CARD_PRESENT && s.app == Some(msg::APP_READY) => Sim::Ready,
            Some(s)
                if s.card == msg::CARD_PRESENT
                    && matches!(s.app, Some(msg::APP_PIN | msg::APP_PUK)) =>
            {
                props.pin_retries = s.pin1_retries.into();
                Sim::Locked
            }
            _ if self.sim == Sim::Unknown && self.started.elapsed() < SIM_WAIT => Sim::Unknown,
            _ => Sim::Missing,
        };
        self.ask_at = (read == Sim::Unknown).then(|| Instant::now() + SIM_ASK);
        if read == self.sim {
            return Ok(());
        }
        log(match read {
            Sim::Unknown => "SIM: not read yet",
            Sim::Missing => "SIM: none",
            Sim::Locked => "SIM: locked",
            Sim::Ready => "SIM: ready",
        });
        self.sim = read;
        self.phonebook = (read == Sim::Ready).then(|| {
            let files = SimFiles::new(self.port.clone());
            Phonebook::open(d.ex, d.bus.clone(), files)
        });
        d.bus.contacts_changed();
        match read {
            Sim::Unknown => Ok(()),
            Sim::Ready => {
                props.state = "searching".into();
                d.publish_modem(props);
                self.send_carrier_config(d, props).await
            }
            Sim::Locked | Sim::Missing => {
                props.state = if read == Sim::Locked {
                    "locked"
                } else {
                    "no-sim"
                }
                .into();
                d.publish_modem(props);
                self.carrier = None;
                self.ims.stopped();
                self.publish_ims(d, props);
                self.calls.end_all();
                self.publish_calls(d).await?;
                // Without a SIM the CP keeps its default config; the radio
                // still comes on, for emergency calls once those exist.
                if self.phase != Phase::Up {
                    self.radio_up(d, props).await?;
                }
                Ok(())
            }
        }
    }

    /// Picks the carrier config from the SIM and tells the CP. Anything that
    /// fails leaves the CP's default config and turns the radio on.
    async fn send_carrier_config(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        let sim = match self.sim_identity().await {
            Ok(sim) => sim,
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(e) => {
                log(format!(
                    "reading the SIM: {e}; the modem keeps its default carrier config"
                ));
                return self.radio_up(d, props).await;
            }
        };
        let found = carrier::open(&self.cfg.cfg_db)
            .map_err(|e| format!("{}: {e}", self.cfg.cfg_db.display()))
            .and_then(|db| carrier::lookup(&db, &sim));
        let c = match found {
            Ok(c) => c,
            Err(e) => {
                log(format!("{e}; the modem keeps its default carrier config"));
                return self.radio_up(d, props).await;
            }
        };
        log(format!(
            "SIM of {} ({}): carrier {} {:?}, confpack entry {} {:?}",
            &sim.imsi[..sim.imsi.len().min(6)],
            if sim.gid1.is_empty() {
                "no GID1"
            } else {
                "GID1"
            },
            c.id,
            c.name.as_deref().unwrap_or("?"),
            c.config_id,
            c.config_name.as_deref().unwrap_or("?")
        ));
        self.carrier = c.config_name;
        // A fresh CP's radio is in no state yet (IND_RADIO_STATE_CHANGED 0):
        // it accepts the config but reads the confpack only once the radio
        // is off.
        self.step(
            "radio off",
            id::SET_RADIO_POWER,
            &msg::radio_power(false),
            ASK * 2,
        )
        .await?;
        let payload = msg::carrier_config(&self.cfg.confpack, &c.manifest);
        if !self
            .step(
                "carrier config",
                id::SET_CP_CARRIER_CONFIG,
                &payload,
                CARRIER_WAIT,
            )
            .await?
        {
            return self.radio_up(d, props).await;
        }
        self.phase = Phase::Carrier;
        self.deadline = Some(Instant::now() + CARRIER_WAIT);
        self.poke_at = Some(Instant::now() + CARRIER_POKE);
        Ok(())
    }

    async fn sim_identity(&self) -> std::result::Result<carrier::Sim, SitError> {
        let imsi = msg::digits(&self.ask(id::GET_IMSI, &msg::get_imsi()).await?)
            .ok_or(SitError::Malformed("IMSI"))?;
        let iccid = decode_iccid(&self.read_ef(0x08, [0x2f, 0xe2], 10).await?);
        // EF_GID1 is optional: no file, no MVNO marker.
        let gid1 = match self.read_ef(0x00, [0x6f, 0x3e], 0).await {
            Ok(b) => b.iter().map(|b| format!("{b:02X}")).collect(),
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(_) => String::new(),
        };
        Ok(carrier::Sim { imsi, gid1, iccid })
    }

    /// Reads a transparent EF over a logical channel opened on the USIM, so
    /// the CP's own selection on the basic channel is left alone. `p1` 0x08
    /// selects by path from the MF, 0x00 by id under the USIM. `le` 0 reads
    /// the whole file.
    async fn read_ef(&self, p1: u8, file: [u8; 2], le: u8) -> Result<Vec<u8>> {
        let open = self
            .ask(id::OPEN_SIM_CHANNEL_WITH_P2, &msg::open_usim_channel())
            .await?;
        let ch = msg::channel(&open).ok_or(SitError::Malformed("SIM channel"))?;
        let read = self.read_on(ch, p1, file, le).await;
        if let Err(e) = self.ask(id::CLOSE_SIM_CHANNEL, &ch.to_le_bytes()).await {
            log(format!("closing SIM channel {ch}: {e}"));
        }
        read
    }

    async fn read_on(&self, ch: u32, p1: u8, file: [u8; 2], mut le: u8) -> Result<Vec<u8>> {
        // P2 0x04: return the FCP. 9000 or 61xx: selected either way.
        let select = msg::apdu(ch, 0xa4, p1, 0x04, 2, &file);
        let p = self.ask(id::TRANSMIT_SIM_APDU_CHANNEL, &select).await?;
        match msg::apdu_answer(&p) {
            Some((0x9000, _)) => {}
            Some((sw, _)) if sw >> 8 == 0x61 => {}
            _ => return Err(SitError::Malformed("SELECT refused")),
        }
        for _ in 0..2 {
            let read = msg::apdu(ch, 0xb0, 0, 0, le, &[]);
            let p = self.ask(id::TRANSMIT_SIM_APDU_CHANNEL, &read).await?;
            match msg::apdu_answer(&p) {
                Some((0x9000, data)) if !data.is_empty() => return Ok(data.to_vec()),
                // Wrong length: the card names the right one.
                Some((sw, _)) if sw >> 8 == 0x6c => le = sw as u8,
                _ => break,
            }
        }
        Err(SitError::Malformed("READ BINARY refused"))
    }

    /// Configures the radio and turns it on. Only radio on is fatal.
    async fn radio_up(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        self.deadline = None;
        self.ims.stopped();
        self.publish_ims(d, props);
        self.calls.end_all();
        self.publish_calls(d).await?;
        let cfg = &self.cfg;
        // The CP takes this config only with the radio off; a fresh CP may
        // call its radio on already.
        self.step(
            "radio off",
            id::SET_RADIO_POWER,
            &msg::radio_power(false),
            ASK * 2,
        )
        .await?;
        self.step(
            "indication filter",
            id::SET_IND_FILTER,
            &msg::IND_FILTER_ALL,
            ASK,
        )
        .await?;
        self.step("NR mode", id::SET_NR_MODE, &[cfg.nr_mode], ASK)
            .await?;
        let pref = cfg.preferred_network_type.to_le_bytes();
        self.step(
            "preferred network type",
            id::SET_PREFERRED_NTW_TYPE,
            &pref,
            ASK,
        )
        .await?;
        // The IMS profile, for every SIM: the carriers on Verizon's network
        // do not attach without it (with the attach flag), and the CP's IMS
        // stack uses its APN.
        if self.sim == Sim::Ready {
            let extras = cfg.extras(self.carrier.as_deref());
            let profile = msg::ims_data_profile(extras.ims_apn(), extras.ims_attach());
            self.step("IMS data profile", id::SET_DATA_PROFILE, &profile, ASK)
                .await?;
        }
        // The attach APN is the network's unless apn.toml names one.
        let apn = match config::apn_override(Path::new(config::APN_FILE)) {
            Ok(apn) => apn.unwrap_or_default(),
            Err(e) => {
                log(e);
                String::new()
            }
        };
        let attach = msg::attach_apn(ATTACH_CID, &apn, msg::PDP_IPV4V6);
        self.step(
            "attach APN",
            id::SET_INITIAL_ATTACH_APN,
            &attach,
            ASK + ASK / 2,
        )
        .await?;
        // Busy right after a carrier config: a few tries. Without a SIM it
        // is refused (0x20000) however often it is asked.
        let tries = if self.sim == Sim::Ready { 6 } else { 1 };
        for attempt in 0..tries {
            if attempt > 0 {
                Timer::after(Duration::from_secs(3)).await;
            }
            if self
                .step("allowing data", id::SET_PS_SERVICE, &[1], ASK * 3)
                .await?
            {
                break;
            }
        }
        if !d.settings.radio_enabled {
            self.phase = Phase::Up;
            props.radio_powered = false;
            props.state = "off".into();
            props.technology = "none".into();
            props.signal = 0;
            props.operator.clear();
            props.roaming = false;
            props.attached = false;
            self.attached = false;
            d.publish_modem(props);
            d.publish_data("off");
            return Ok(());
        }
        self.port
            .request(id::SET_RADIO_POWER, &msg::radio_power(true), ASK * 2)
            .await
            .map_err(|e| match e {
                SitError::Gone => SitError::Gone,
                e => {
                    log(format!("radio on: {e}"));
                    e
                }
            })?;
        log(format!(
            "radio on, carrier config {}",
            self.carrier.as_deref().unwrap_or("default")
        ));
        // Room for messages: the CP hands over what it held.
        self.step(
            "SMS memory status",
            id::SEND_SMS_MEM_STATUS,
            &sms::MEMORY_AVAILABLE,
            ASK,
        )
        .await?;
        self.phase = Phase::Up;
        self.refresh_network(d, props, true).await
    }

    /// Registration, network type, operator and refusals from the CS and PS
    /// registration states.
    async fn refresh_network(
        &mut self,
        d: &Daemon<'_>,
        props: &mut ModemProps,
        signal: bool,
    ) -> Result<()> {
        props.radio_powered = d.settings.radio_enabled;
        if !d.settings.radio_enabled {
            props.state = "off".into();
            props.technology = "none".into();
            props.signal = 0;
            props.operator.clear();
            props.roaming = false;
            props.attached = false;
            self.attached = false;
            d.publish_modem(props);
            d.publish_data("off");
            return Ok(());
        }
        let state = |ps: bool| {
            let port = &self.port;
            async move {
                let which = if ps {
                    id::GET_PS_REG_STATE
                } else {
                    id::GET_CS_REG_STATE
                };
                match port.request(which, &[], ASK).await {
                    Ok(p) => Ok(msg::reg_state(&p, ps)),
                    Err(SitError::Gone) => Err(SitError::Gone),
                    Err(e) => {
                        let domain = if ps { "PS" } else { "CS" };
                        log(format!("{domain} registration: {e}"));
                        Ok(None)
                    }
                }
            }
        };
        let ps = state(true).await?.unwrap_or_default();
        let cs = state(false).await?.unwrap_or_default();
        let on = |r: Reg| matches!(r, Reg::Home | Reg::Roaming);
        let (ps_reg, cs_reg) = (msg::reg(ps.state), msg::reg(cs.state));
        let registered = on(ps_reg) || on(cs_reg);
        let technology = match () {
            _ if on(ps_reg) => msg::technology(ps.rat),
            _ if on(cs_reg) => msg::technology(cs.rat),
            _ => "none",
        };
        let was = (
            props.state.clone(),
            props.technology.clone(),
            props.attached,
        );
        props.attached = on(ps_reg);
        props.roaming = ps_reg == Reg::Roaming || cs_reg == Reg::Roaming;
        props.state = match self.sim {
            Sim::Missing => "no-sim",
            Sim::Locked => "locked",
            Sim::Unknown => "starting",
            Sim::Ready if registered => "registered",
            Sim::Ready => "searching",
        }
        .into();
        let radio_changed = technology != props.technology;
        props.technology = technology.into();
        props.operator = String::new();
        if registered {
            match self.ask(id::GET_OPERATOR, &[]).await {
                Ok(p) => {
                    if let Some((plmn, short, long)) = msg::operator(&p) {
                        self.plmn = plmn.clone();
                        props.operator = long.or(short).or(plmn).unwrap_or_default();
                    }
                }
                Err(SitError::Gone) => return Err(SitError::Gone),
                Err(e) => log(format!("operator: {e}")),
            }
        }
        for (domain, r) in [(2u8, ps), (1, cs)] {
            if msg::reg(r.state) == Reg::Denied
                && r.reject_cause != 0
                && self.reject != Some((domain, r.reject_cause))
            {
                self.reject = Some((domain, r.reject_cause));
                props.last_reject = (reject_words(domain, r.reject_cause, r.rat), Moment::now());
                log(format!("network reject: {}", props.last_reject.0));
            }
        }
        if registered {
            self.reject = None;
        }
        if was
            != (
                props.state.clone(),
                props.technology.clone(),
                props.attached,
            )
        {
            let packet = if props.attached {
                "attached"
            } else {
                "detached"
            };
            log(format!(
                "network: {}, {technology}, packet service {packet}",
                props.state
            ));
        }
        if signal || radio_changed {
            props.signal = match self.ask(id::GET_SIGNAL_STRENGTH, &[]).await {
                Ok(p) => msg::lte_signal(&p).unwrap_or(0),
                Err(SitError::Gone) => return Err(SitError::Gone),
                Err(e) => {
                    log(format!("signal: {e}"));
                    0
                }
            };
        }
        d.publish_modem(props);
        self.attached = props.attached;
        self.check_data(d).await?;
        self.check_ims(d, props).await
    }

    /// Starts IMS once packet service is attached with a SIM.
    async fn check_ims(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        let ready = self.phase == Phase::Up && self.sim == Sim::Ready && self.attached;
        let extras = self.cfg.extras(self.carrier.as_deref());
        self.ims.check(&self.port, ready, &extras).await?;
        self.publish_ims(d, props);
        Ok(())
    }

    fn publish_ims(&self, d: &Daemon<'_>, props: &mut ModemProps) {
        self.ims_up.set(self.ims.state == State::Registered);
        let shown = self.ims.state.shown();
        if props.ims != shown {
            props.ims = shown.into();
            d.publish_modem(props);
        }
    }

    /// Brings the data call up when it is wanted and possible, unless a
    /// retry is pending.
    async fn check_data(&mut self, d: &Daemon<'_>) -> Result<()> {
        if !d.settings.data_enabled {
            if self.data.call.is_some() {
                self.data.stop(&self.port).await?;
            }
            d.publish_data("off");
            return Ok(());
        }
        if self.data.call.is_some() || self.data.retry_at.is_some() {
            return Ok(());
        }
        d.publish_data("connecting");
        if self.phase != Phase::Up || self.sim != Sim::Ready || !self.attached {
            return Ok(());
        }
        let apn = self.pick_apn();
        match self.data.start(&self.port, &apn).await {
            Ok(call) => {
                self.data.retry = data::FIRST_RETRY;
                log(format!(
                    "data call up on {}: {} {}, mtu {}, dns {}",
                    data::LINK,
                    call.ipv4.map_or("-".into(), |a| a.to_string()),
                    call.ipv6.map_or("-".into(), |a| a.to_string()),
                    call.mtu,
                    call.dns4
                        .iter()
                        .map(ToString::to_string)
                        .chain(call.dns6.iter().map(ToString::to_string))
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
                d.update_data(|p| {
                    p.state = "connected".into();
                    p.interface = data::LINK.into();
                    p.apn = apn;
                    p.address = data::shown_address(&call);
                    p.dns = call
                        .dns4
                        .iter()
                        .map(ToString::to_string)
                        .chain(call.dns6.iter().map(ToString::to_string))
                        .collect();
                    p.mtu = call.mtu.into();
                    p.since = Moment::now();
                    p.retry_at = Moment::NEVER;
                });
                self.data.set_dns(d.bus.connection()).await;
                self.data.follow_routes(d.bus.connection()).await;
                Ok(())
            }
            Err(Failure::Port(SitError::Gone)) => Err(SitError::Gone),
            Err(e) => {
                log(format!("data call: {e}"));
                self.data.lost();
                d.update_data(|p| {
                    p.apn = apn;
                    p.last_failure = (format!("Could not start: {e}"), Moment::now());
                });
                self.retry_data(d);
                Ok(())
            }
        }
    }

    fn retry_data(&mut self, d: &Daemon<'_>) {
        let wait = self.data.schedule_retry();
        let at = Moment::now() + wait;
        d.publish_data("connecting");
        d.update_data(|p| p.retry_at = at);
    }

    /// The CP's data calls changed: the call may have gone down.
    async fn on_data_calls(&mut self, d: &Daemon<'_>) -> Result<()> {
        if self.data.call.is_none() {
            return Ok(());
        }
        let call = match self.data.listed(&self.port).await {
            Ok(call) => call,
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(e) => {
                log(format!("data calls: {e}"));
                return Ok(());
            }
        };
        if call.as_ref().is_some_and(|c| c.active) {
            return Ok(());
        }
        let cause = call.map_or(0, |c| c.fail_cause);
        log(format!(
            "the network ended the data call (cause {cause:#x})"
        ));
        self.data.lost();
        d.update_data(|p| {
            p.drops += 1;
            p.last_failure = (
                format!("The network ended it (cause {cause:#x})"),
                Moment::now(),
            );
        });
        self.retry_data(d);
        Ok(())
    }

    /// The APN for the internet call: the device's override, else the
    /// provider database for the registered network, else the network's
    /// choice (empty).
    /// Fetches the oldest MMS notice due, if any, unless a fetch runs: the
    /// MMS call comes up, the fetch runs on a thread and answers with
    /// Event::Mms. Otherwise looks again when the next notice falls due.
    async fn next_mms(&mut self, d: &Daemon<'_>) -> Result<()> {
        if self.mms_busy {
            return Ok(());
        }
        let now_s = now();
        let due = d.store.lock().unwrap().mms_due(now_s);
        let notice = match due {
            Ok(due) => match due.into_iter().next() {
                Some(n) => n,
                None => {
                    let next = d.store.lock().unwrap().mms_next().ok().flatten();
                    self.mms_at = next.map(|t| {
                        Instant::now() + Duration::from_secs(t.saturating_sub(now_s).max(1) as u64)
                    });
                    return Ok(());
                }
            },
            Err(e) => {
                log(format!("MMS notices: {e}"));
                return Ok(());
            }
        };
        if self.phase != Phase::Up || self.sim != Sim::Ready || !self.attached {
            self.mms_at = Some(Instant::now() + MMS_WAIT);
            return Ok(());
        }
        let Some((apn, mmsc, proxy)) = self.mms_settings() else {
            log("MMS: no MMS APN for this carrier; notices wait");
            self.mms_retry(d, &notice);
            return Ok(());
        };
        log(format!("MMS: fetching over APN {apn:?}"));
        match self.mms.start(&self.port, &apn).await {
            Ok(_) => {}
            Err(Failure::Port(SitError::Gone)) => return Err(SitError::Gone),
            Err(e) => {
                log(format!("MMS call: {e}"));
                self.mms.lost();
                self.mms_retry(d, &notice);
                return Ok(());
            }
        }
        let extras = self.cfg.extras(self.carrier.as_deref());
        let fetch_url = fetch::message_url(
            &notice.location,
            &notice.transaction_id,
            extras.mms_append_transaction_id.unwrap_or(false),
        );
        let notify_url = if extras.mms_notify_location.unwrap_or(false) {
            Some(fetch_url)
        } else {
            Some(mmsc)
        };
        let templates = extras.mms_headers.clone().unwrap_or_default();
        let headers = fetch::headers(&templates, self.ims.number.as_deref());
        if headers.len() < templates.len() {
            log("MMS: the phone's number is unknown; its headers are left out");
        }
        let job = fetch::Job {
            transaction_id: notice.transaction_id.clone(),
            location: notice.location.clone(),
            notify_url,
            append_transaction_id: extras.mms_append_transaction_id.unwrap_or(false),
            proxy,
            headers,
            link: data::MMS_LINK,
            dns: self.mms.dns().to_vec(),
            dir: fetch::dir_for(
                &Path::new(config::STATE_DIR).join("mms"),
                &notice.transaction_id,
            ),
        };
        let events = self.events.clone();
        self.mms_busy = true;
        std::thread::spawn(move || {
            let result = fetch::run(&job);
            let _ = events.send_blocking(Event::Mms(notice, result));
        });
        Ok(())
    }

    /// The carrier's MMS APN, MMSC and proxy: its extras', else the
    /// provider database's for the registered network.
    fn mms_settings(&self) -> Option<(String, String, Option<String>)> {
        let extras = self.cfg.extras(self.carrier.as_deref());
        if let (Some(apn), Some(mmsc)) = (&extras.mms_apn, &extras.mmsc) {
            return Some((apn.clone(), mmsc.clone(), extras.mms_proxy.clone()));
        }
        let plmn = self.plmn.as_deref()?;
        let (mcc, mnc) = (plmn.get(..3)?.parse().ok()?, plmn.get(3..)?.parse().ok()?);
        let xml = std::fs::read_to_string(crate::apn::PROVIDERS).ok()?;
        crate::apn::mms_from_providers(&xml, mcc, mnc)
    }

    /// Tries the notice again later: 30 s, doubling, up to an hour.
    fn mms_retry(&mut self, d: &Daemon<'_>, notice: &MmsNotice) {
        let wait = MMS_FIRST_RETRY
            .saturating_mul(1 << notice.attempts.min(8))
            .min(MMS_LAST_RETRY);
        if let Err(e) = d
            .store
            .lock()
            .unwrap()
            .mms_retry(&notice.transaction_id, now() + wait.as_secs() as i64)
        {
            log(format!("MMS notices: {e}"));
        }
        self.mms_at = Some(Instant::now() + MMS_WAIT.min(wait));
    }

    /// A fetch ended: the MMS call goes down, the message is stored and
    /// announced, or the notice waits for another try.
    async fn on_mms(
        &mut self,
        d: &Daemon<'_>,
        notice: MmsNotice,
        result: std::result::Result<fetch::Fetched, fetch::Failure>,
    ) -> Result<()> {
        self.mms_busy = false;
        self.mms.stop(&self.port).await?;
        match result {
            Ok(f) => {
                let size: u64 = f.parts.iter().map(|p| p.3).sum();
                log(format!(
                    "MMS fetched: {} part(s), {size} octets, {} characters of text",
                    f.parts.len(),
                    f.text.chars().count()
                ));
                let sender = f.sender.as_deref().unwrap_or(&notice.sender);
                let time = f.date.unwrap_or_else(now);
                let stored = d.store.lock().unwrap().mms_fetched(
                    &notice.transaction_id,
                    sender,
                    &f.text,
                    ONE_SLOT,
                    time,
                    &f.parts,
                );
                match stored {
                    Ok((id, Some(peer))) => d.bus.message_received(id, &peer),
                    Ok((_, None)) => {}
                    Err(e) => log(format!("storing an MMS: {e}")),
                }
            }
            Err(e) => {
                log(format!("MMS fetch: {e}"));
                let notice = match e {
                    // Refused or unreadable: not again before the longest
                    // wait, an hour, until the notice expires.
                    fetch::Failure::Never(_) => MmsNotice {
                        attempts: 16,
                        ..notice
                    },
                    fetch::Failure::Again(_) => notice,
                };
                self.mms_retry(d, &notice);
            }
        }
        self.mms_at = Some(Instant::now());
        Ok(())
    }

    fn pick_apn(&self) -> String {
        match config::apn_override(Path::new(config::APN_FILE)) {
            Ok(Some(apn)) => return apn,
            Ok(None) => {}
            Err(e) => log(e),
        }
        let extras = self.cfg.extras(self.carrier.as_deref());
        self.plmn
            .as_deref()
            .and_then(|plmn| data::apn_for_plmn(plmn, Some(extras.ims_apn())))
            .unwrap_or_default()
    }

    async fn on_ind(
        &mut self,
        d: &Daemon<'_>,
        props: &mut ModemProps,
        id: u16,
        p: &[u8],
    ) -> Result<()> {
        match id {
            id::IND_SIM_STATUS_CHANGED | id::IND_SIM_SLOT_STATUS_CHANGED => {
                self.read_sim(d, props).await?
            }
            id::IND_CP_CARRIER_CONFIG_STATUS if self.phase == Phase::Carrier => {
                match msg::carrier_status(p) {
                    CarrierStatus::Loading => log("carrier config loading"),
                    CarrierStatus::Loaded => {
                        log("carrier config loaded");
                        self.phase = Phase::Settle;
                        self.deadline = Some(Instant::now() + CARRIER_SETTLE);
                    }
                    CarrierStatus::Unchanged => {
                        log("carrier config already loaded");
                        self.radio_up(d, props).await?;
                    }
                    CarrierStatus::Other => {
                        log(format!("carrier config status {}", hex(p)));
                        self.radio_up(d, props).await?;
                    }
                }
            }
            id::IND_CP_CARRIER_SIM_INFO => log(format!("carrier SIM info, {} bytes", p.len())),
            id::IND_NTW_STATE_CHANGED
            | id::IND_REGISTRATION_FAILED
            | id::IND_RADIO_STATE_CHANGED
                if self.phase == Phase::Up && self.check_at.is_none() =>
            {
                self.check_at = Some(Instant::now() + CHECK_DELAY);
            }
            id::IND_SIGNAL_STRENGTH if self.phase == Phase::Up => {
                if let Some(signal) = msg::lte_signal(p).filter(|&s| s != props.signal) {
                    props.signal = signal;
                    d.publish_modem(props);
                }
            }
            id::IND_DATA_CALL_LIST_CHANGED => {
                self.on_data_calls(d).await?;
                self.ims.on_calls(&self.port).await?;
                self.publish_ims(d, props);
            }
            id::IND_AIMS_REGISTRATION => {
                self.ims.on_registration(&self.port, p).await?;
                self.publish_ims(d, props);
            }
            id::IND_NEW_SMS
            | id::IND_NEW_SMS_STATUS_REPORT
            | id::IND_AIMS_NEW_SMS
            | id::IND_AIMS_NEW_SMS_STATUS_REPORT => self.on_sms(d, id, p).await?,
            id::IND_AIMS_CALL_RING => match calls::ring(p) {
                Some((cp, number)) => {
                    log(format!(
                        "call {}: ringing, from {}",
                        calls::bus_id(cp),
                        shown(&number)
                    ));
                    self.calls.on_ring(cp, number);
                    self.publish_calls(d).await?;
                }
                // The payload holds the caller's number: its length only.
                None => log(format!("call ring: undecodable, {} octets", p.len())),
            },
            id::IND_AIMS_CALL_STATUS => match calls::status(p) {
                Some(s) => {
                    let (id, state, cause) = (calls::bus_id(s.cp), s.state, s.end_cause);
                    if self.calls.on_status(s)
                        && let Some((reply, _)) = self.dial.take()
                    {
                        let _ = reply.try_send(Ok(id));
                    }
                    if state == crate::voice::State::Ended {
                        log(format!("call {id}: end cause {cause}"));
                    }
                    self.publish_calls(d).await?;
                }
                // The payload holds both numbers of the call: its length only.
                None => log(format!("call status: undecodable, {} octets", p.len())),
            },
            id::IND_AIMS_CALL_MANAGE => {
                if let Some((id, hold, error)) = calls::manage_failed(p) {
                    let what = if hold { "hold" } else { "resume" };
                    log(format!(
                        "call {id}: the network refused {what} (error {error})"
                    ));
                }
            }
            id::IND_PHONE_RESET | id::IND_MODEM_RESTART => {
                log(format!("the modem reports a reset ({id:#06x})"))
            }
            _ => {}
        }
        Ok(())
    }

    /// Publishes the calls, logs the ended ones, and switches the CP's half
    /// of call audio as calls need it.
    async fn publish_calls(&mut self, d: &Daemon<'_>) -> Result<()> {
        update_calls(d, &mut self.tracked, ONE_SLOT, self.calls.take());
        let need = self.calls.need_audio();
        if need && !self.audio_on {
            self.audio_on = true;
            log("call audio on the modem's side");
            self.step("audio clock", id::SET_AUDIO_CLK, &calls::AUDIO_CLK_ON, ASK)
                .await?;
            self.step(
                "audio path",
                id::SET_AUDIOPATH,
                &calls::AUDIO_PATH_HANDSET,
                ASK,
            )
            .await?;
            self.step("unmute", id::SET_MUTE, &calls::UNMUTE, ASK)
                .await?;
        } else if self.audio_on && self.calls.list.is_empty() {
            self.audio_on = false;
            self.step("audio clock", id::SET_AUDIO_CLK, &calls::AUDIO_CLK_OFF, ASK)
                .await?;
        }
        Ok(())
    }

    /// Places a call over IMS. The reply waits for the call to show in a
    /// status, which gives its id.
    async fn dial(
        &mut self,
        number: String,
        reply: async_channel::Sender<std::result::Result<u8, Error>>,
    ) -> Result<()> {
        let refused = if !self.ims_up.get() {
            Some(Error::NotSupported(
                "calls without IMS: not on this modem yet".into(),
            ))
        } else if self.dial.is_some() {
            Some(Error::NotReady("another call is being placed".into()))
        } else {
            None
        };
        if let Some(e) = refused {
            let _ = reply.try_send(Err(e));
            return Ok(());
        }
        let Some(payload) = calls::dial(&number) else {
            let _ = reply.try_send(Err(Error::InvalidArgs(format!("not a number: {number}"))));
            return Ok(());
        };
        log(format!("dialing {}", shown(&number)));
        match self.port.request(id::AIMS_DIAL, &payload, DIAL_ASK).await {
            Ok(_) => self.dial = Some((reply, Instant::now() + DIAL_WAIT)),
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(e) => {
                log(format!("dial: {e}"));
                let _ = reply.try_send(Err(Error::Failed(format!("the modem refused: {e}"))));
            }
        }
        Ok(())
    }

    /// A call request whose refusal goes back to the caller.
    async fn call_request(
        &self,
        req: u16,
        payload: &[u8],
    ) -> Result<std::result::Result<(), Error>> {
        match self.port.request(req, payload, ASK).await {
            Ok(_) => Ok(Ok(())),
            Err(SitError::Gone) => Err(SitError::Gone),
            Err(e) => {
                log(format!("call request {req:#06x}: {e}"));
                Ok(Err(Error::Failed(format!("the modem refused: {e}"))))
            }
        }
    }

    /// Stores a message or status report, then acks it on its path: if
    /// dmail dies in between, the network sends it again and the store
    /// ignores the copy.
    async fn on_sms(&mut self, d: &Daemon<'_>, ind: u16, p: &[u8]) -> Result<()> {
        let m = match sms::incoming(ind, p) {
            Some(Ok(m)) => m,
            Some(Err(why)) => {
                // The payload holds the sender's number: its length only.
                log(format!(
                    "SMS indication {ind:#06x}: {why}, {} octets",
                    p.len()
                ));
                return Ok(());
            }
            None => return Ok(()),
        };
        let taken = match sms::tpdu(m.pdu) {
            Some(tpdu) => {
                receive(&d.bus, &d.store, ONE_SLOT, tpdu, true);
                // It may have been an MMS notice.
                self.mms_at = Some(Instant::now());
                true
            }
            None => {
                log(format!(
                    "undecodable SMS: {} octets, first {:#04x}",
                    m.pdu.len(),
                    m.pdu.first().copied().unwrap_or(0)
                ));
                false
            }
        };
        let (req, ack) = sms::ack(&m, taken);
        self.step("SMS ack", req, &ack, ASK).await?;
        Ok(())
    }

    async fn on_timer(&mut self, d: &Daemon<'_>, props: &mut ModemProps) -> Result<()> {
        let now = Instant::now();
        let due = |t: Option<Instant>| t.is_some_and(|t| t <= now);
        if due(self.ask_at) {
            self.ask_at = None;
            self.read_sim(d, props).await?;
        }
        if due(self.deadline) {
            self.deadline = None;
            match self.phase {
                Phase::Carrier => {
                    log("no carrier config status from the modem");
                    self.radio_up(d, props).await?;
                }
                Phase::Settle => self.radio_up(d, props).await?,
                Phase::Sim | Phase::Up => {}
            }
        }
        if due(self.check_at) {
            self.check_at = None;
            self.refresh_network(d, props, false).await?;
        }
        if due(self.data.retry_at) {
            self.data.retry_at = None;
            self.check_data(d).await?;
        }
        if due(self.mms_at) {
            self.mms_at = None;
            self.next_mms(d).await?;
        }
        if due(self.ims.at) {
            self.ims.on_timer(&self.port).await?;
            self.check_ims(d, props).await?;
        }
        if self.dial.as_ref().is_some_and(|(_, at)| *at <= now)
            && let Some((reply, _)) = self.dial.take()
        {
            log("dial: no call showed up");
            let _ = reply.try_send(Err(Error::Failed("the call did not start".into())));
        }
        if due(self.poke_at) {
            self.poke_at = None;
            if self.phase == Phase::Carrier {
                match self.ask(id::GET_RADIO_POWER, &[]).await {
                    Err(SitError::Gone) => return Err(SitError::Gone),
                    _ => self.poke_at = Some(Instant::now() + CARRIER_POKE),
                }
            }
        }
        Ok(())
    }

    async fn on_command(
        &mut self,
        d: &mut Daemon<'_>,
        props: &mut ModemProps,
        command: Command,
    ) -> Result<()> {
        let not_yet = |what: &str| Error::NotSupported(format!("{what}: not on this modem yet"));
        match command {
            // TODO: the verify-PIN message is not known yet (DESIGN.md, SIT).
            Command::UnlockPin(_, _, reply) => {
                let _ = reply.try_send(Err(not_yet("SIM PIN")));
            }
            Command::SetData(enabled, reply) => {
                d.settings.data_enabled = enabled;
                d.save(config::DATA_ENABLED, enabled.into());
                let _ = reply.try_send(Ok(()));
                self.data.retry = data::FIRST_RETRY;
                self.data.retry_at = None;
                self.check_data(d).await?;
            }
            Command::Reconnect(reply) => {
                if !d.settings.data_enabled {
                    let _ = reply.try_send(Err(Error::NotReady("mobile data is off".into())));
                    return Ok(());
                }
                let _ = reply.try_send(Ok(()));
                log("reconnecting mobile data, as asked");
                self.data.stop(&self.port).await?;
                self.data.retry = data::FIRST_RETRY;
                self.check_data(d).await?;
            }
            Command::SetRadioPower(powered, reply) => {
                d.settings.radio_enabled = powered;
                d.save(config::RADIO_ENABLED, powered.into());
                props.radio_powered = powered;
                if !powered {
                    log("turning cellular radio off");
                    self.data.stop(&self.port).await?;
                    self.ims.stopped();
                    self.publish_ims(d, props);
                    self.step(
                        "radio off",
                        id::SET_RADIO_POWER,
                        &msg::radio_power(false),
                        ASK * 2,
                    )
                    .await?;
                    props.state = "off".into();
                    props.technology = "none".into();
                    props.signal = 0;
                    props.operator.clear();
                    props.roaming = false;
                    props.attached = false;
                    self.attached = false;
                    d.publish_modem(props);
                    d.publish_data("off");
                    let _ = reply.try_send(Ok(()));
                } else if self.phase == Phase::Up {
                    log("turning cellular radio on");
                    let up = self.radio_up(d, props).await;
                    let _ = reply.try_send(match &up {
                        Ok(()) => Ok(()),
                        Err(e) => Err(Error::Failed(e.to_string())),
                    });
                    up?;
                } else {
                    d.publish_modem(props);
                    let _ = reply.try_send(Ok(()));
                }
            }
            Command::RestartRadio(reply) => {
                if !d.settings.radio_enabled {
                    let _ = reply.try_send(Err(Error::NotReady("the radio is off".into())));
                    return Ok(());
                }
                if self.phase != Phase::Up {
                    let _ = reply.try_send(Err(Error::NotReady("the radio is not up yet".into())));
                    return Ok(());
                }
                log("restarting the radio, as asked");
                self.step(
                    "radio off",
                    id::SET_RADIO_POWER,
                    &msg::radio_power(false),
                    ASK * 2,
                )
                .await?;
                Timer::after(RADIO_OFF).await;
                let up = self.radio_up(d, props).await;
                let _ = reply.try_send(match &up {
                    Ok(()) => Ok(()),
                    Err(e) => Err(Error::Failed(e.to_string())),
                });
                up?;
            }
            Command::SetPreferredMode(_, reply) => {
                let _ = reply.try_send(Err(Error::NotSupported(
                    "preferred network mode is not implemented on SIT modems".into(),
                )));
            }
            // The life loop ends the life for it.
            Command::Restart(reply) => {
                let _ = reply.try_send(Err(Error::Failed("not here".into())));
            }
            // Slot 2 is the eSIM, which needs an LPA.
            Command::SetSimSlot(slot, reply) => {
                let _ = reply.try_send(one_sim(slot, true));
            }
            Command::SetSimEnabled(slot, on, reply) => {
                let _ = reply.try_send(one_sim(slot, on));
            }
            Command::SetCallSlot(slot, reply) => d.set_call_slot(slot, reply),
            Command::SetMessageSlot(slot, reply) => d.set_message_slot(slot, reply),
            Command::SetDeliveryReports(enabled, reply) => {
                d.set_delivery_reports(enabled, reply).await;
            }
            Command::Send(id) => {
                if self
                    .sms
                    .try_send((id, d.settings.delivery_reports))
                    .is_err()
                {
                    fail_send(&d.bus, &d.store, id).await;
                }
            }
            Command::Dial(_, number, reply) => self.dial(number, reply).await?,
            Command::Answer(id, reply) => {
                let done = match calls::cp_id(id).filter(|_| self.calls.has(id)) {
                    Some(_) => self.call_request(id::AIMS_ANSWER, &calls::answer()).await?,
                    None => Err(Error::InvalidArgs(format!("no call {id}"))),
                };
                let _ = reply.try_send(done);
            }
            Command::Hangup(id, reply) => {
                let Some(cp) = calls::cp_id(id).filter(|_| self.calls.has(id)) else {
                    let _ = reply.try_send(Err(Error::InvalidArgs(format!("no call {id}"))));
                    return Ok(());
                };
                // Marked first: the call's end can come in before the reply.
                let reject = self.calls.ringing(id);
                if reject && let Some(t) = self.tracked.iter_mut().find(|t| t.call.id == id) {
                    t.declined = true;
                }
                let done = self
                    .call_request(id::AIMS_HANGUP, &calls::hangup(cp, reject))
                    .await?;
                if reject
                    && done.is_err()
                    && let Some(t) = self.tracked.iter_mut().find(|t| t.call.id == id)
                {
                    t.declined = false;
                }
                let _ = reply.try_send(done);
            }
            Command::Hold(id, hold, reply) => {
                use crate::voice::State;
                let from = if hold { State::Active } else { State::Held };
                let done = match (calls::cp_id(id), self.calls.state(id)) {
                    (Some(cp), Some(state)) if state == from => {
                        self.call_request(id::AIMS_CALL_MANAGE, &calls::manage_hold(cp, hold))
                            .await?
                    }
                    (_, Some(state)) => {
                        Err(Error::Failed(format!("call {id} is {}", state.as_str())))
                    }
                    _ => Err(Error::InvalidArgs(format!("no call {id}"))),
                };
                let _ = reply.try_send(done);
            }
            Command::SendDtmf(id, digits, reply) => {
                let Some(cp) = calls::cp_id(id).filter(|_| self.calls.has(id)) else {
                    let _ = reply.try_send(Err(Error::InvalidArgs(format!("no call {id}"))));
                    return Ok(());
                };
                let port = self.port.clone();
                d.ex.spawn(async move {
                    let mut done = Ok(());
                    for digit in digits.bytes() {
                        if let Err(e) = port
                            .request(id::AIMS_SEND_DTMF, &calls::dtmf(cp, digit), ASK)
                            .await
                        {
                            done = Err(Error::Failed(format!("the modem refused: {e}")));
                            break;
                        }
                        Timer::after(DTMF_GAP).await;
                    }
                    let _ = reply.try_send(done);
                })
                .detach();
            }
            Command::LocationStart(_, reply) => {
                let _ = reply.try_send(Err(Error::NotSupported(
                    "this modem has no GNSS engine".into(),
                )));
            }
            Command::LocationStop(name, reply) => {
                d.location.remove(&name);
                let _ = reply.try_send(Ok(()));
            }
            Command::Contacts(request) => match &self.phonebook {
                Some(book) => book.ask(request),
                None => request.refuse_closed(),
            },
            Command::NameLost(name) => {
                d.location.remove(&name);
            }
            Command::Unlocked => self.mms_at = Some(Instant::now()),
        }
        Ok(())
    }
}

/// "4G data: PS services not allowed (cause 7)", as for QMI.
fn reject_words(domain: u8, cause: u8, rat: u8) -> String {
    let words = Reject {
        radio: 0,
        domain,
        cause,
    }
    .cause_name();
    let what = if domain == 1 { "calls and SMS" } else { "data" };
    match msg::technology(rat) {
        "none" => format!("{what}: {words} (cause {cause})"),
        t => format!("{} {what}: {words} (cause {cause})", t.to_uppercase()),
    }
}

/// EF_ICCID: BCD, low nibble first, `F` ends it.
fn decode_iccid(b: &[u8]) -> String {
    b.iter()
        .flat_map(|&b| [b & 0xf, b >> 4])
        .take_while(|&n| n < 10)
        .map(|n| char::from(b'0' + n))
        .collect()
}

/// A phone number for the log: only its last digits, as the log may be
/// shared.
fn shown(number: &str) -> String {
    let chars: Vec<char> = number.chars().collect();
    match chars.len() {
        0 => "a withheld number".into(),
        n if n <= 4 => number.into(),
        n => format!("…{}", chars[n - 4..].iter().collect::<String>()),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Resolves when `/dev/<port>` is created anew: the CP came back ONLINE.
/// Never resolves if /dev cannot be watched.
pub async fn port_appeared(port: &str) {
    match watch_dev(port).await {
        Ok(()) => {}
        Err(e) => {
            log(format!("watching /dev: {e}"));
            future::pending::<()>().await
        }
    }
}

async fn watch_dev(port: &str) -> std::io::Result<()> {
    // SAFETY: plain inotify(7) calls; the fd is owned from here on.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = Async::new(unsafe { OwnedFd::from_raw_fd(fd) })?;
    let dev = c"/dev";
    // SAFETY: a valid fd and a NUL-terminated path.
    if unsafe {
        libc::inotify_add_watch(
            std::os::fd::AsRawFd::as_raw_fd(fd.get_ref()),
            dev.as_ptr(),
            libc::IN_CREATE,
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let mut buf = [0u8; 4096];
    loop {
        let n = fd
            .read_with(|f| {
                // SAFETY: reads into a buffer of the given length.
                let n = unsafe {
                    libc::read(
                        std::os::fd::AsRawFd::as_raw_fd(f),
                        buf.as_mut_ptr().cast(),
                        buf.len(),
                    )
                };
                if n < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            })
            .await?;
        let mut at = 0;
        // struct inotify_event: wd, mask, cookie, len, then the name.
        while at + 16 <= n {
            let len = u32::from_ne_bytes(buf[at + 12..at + 16].try_into().unwrap()) as usize;
            let name = &buf[at + 16..(at + 16 + len).min(n)];
            let name = name.split(|&b| b == 0).next().unwrap_or(&[]);
            if name == port.as_bytes() {
                return Ok(());
            }
            at += 16 + len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iccids() {
        assert_eq!(decode_iccid(&[0x98, 0x41, 0x08, 0xf1]), "8914801");
        assert_eq!(decode_iccid(&[]), "");
    }

    #[test]
    fn rejects_in_words() {
        assert_eq!(
            reject_words(2, 7, 14),
            "4G data: PS services not allowed (cause 7)"
        );
        assert_eq!(
            reject_words(1, 11, 0),
            "calls and SMS: PLMN not allowed (cause 11)"
        );
    }
}
