//! The D-Bus interfaces on `/org/dmail`. zbus runs them on its own thread;
//! anything that needs the modem goes to the core as a `Command`. Messages
//! are read from the store directly.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use async_executor::LocalExecutor;
use futures_lite::StreamExt;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::Value;
use zbus::{Connection, interface};

use crate::clock::{ClockWatch, Moment};
use crate::config::{self, SIM_SLOTS, Settings};
use crate::geoclue;
use crate::phonebook::{Listing, Request};
use crate::sms::pdu;
use crate::sms::store::{Blocked, Conversation, Entry, Found, LoggedCall, SlotRow, Store};

pub const NAME: &str = "org.dmail";
pub const PATH: &str = "/org/dmail";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.dmail.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotSupported(String),
    NotReady(String),
    InvalidArgs(String),
    WrongPin(String),
    /// More than the SIM has room for in one contact.
    TooLong(String),
    /// No room for another contact.
    Full(String),
    Failed(String),
}

pub type Reply = Sender<Result<(), Error>>;

pub enum Command {
    /// For the SIM in the slot.
    UnlockPin(u8, String, Reply),
    SetData(bool, Reply),
    /// End the data session and start a new one.
    Reconnect(Reply),
    /// Radio off (airplane mode) or on.
    SetRadioPower(bool, Reply),
    /// Preferred network mode: "5g" (auto), "4g", or "4g-only".
    SetPreferredMode(String, Reply),
    /// Radio off and on.
    RestartRadio(Reply),
    /// Start the modem over, from its setup.
    Restart(Reply),
    /// The main SIM is the one in this slot.
    SetSimSlot(u8, Reply),
    /// The SIM in the slot is used (true) or not.
    SetSimEnabled(u8, bool, Reply),
    /// Calls, or new conversations, go out on the SIM in the slot.
    SetCallSlot(u8, Reply),
    SetMessageSlot(u8, Reply),
    SetDeliveryReports(bool, Reply),
    /// Send the stored outgoing message with this id.
    Send(u64),
    /// On the SIM in the slot.
    Dial(u8, String, Sender<Result<u8, Error>>),
    Answer(u8, Reply),
    Hangup(u8, Reply),
    SendDtmf(u8, String, Reply),
    /// The call goes on hold (true) or comes back (false).
    Hold(u8, bool, Reply),
    /// This bus name wants location, until it stops or leaves the bus.
    LocationStart(String, Reply),
    LocationStop(String, Reply),
    /// For the open SIMs' phone books.
    Contacts(Request),
    /// A bus name left the bus.
    NameLost(String),
    /// The PIN opened the message store, with what came while the phone was
    /// locked: MMS notices among it are due.
    Unlocked,
}

/// Sends a command to the core and waits for its answer. zbus keeps the
/// interface locked until then: see `Bus`.
async fn ask<T>(
    commands: &Sender<Command>,
    make: impl FnOnce(Sender<Result<T, Error>>) -> Command,
) -> Result<T, Error> {
    let (tx, rx) = async_channel::bounded(1);
    let stopping = |_| Error::Failed("dmail is stopping".into());
    commands.send(make(tx)).await.map_err(stopping)?;
    // Dropped unanswered when the modem or the SIM goes away meanwhile.
    rx.recv()
        .await
        .map_err(|_| Error::NotReady("the modem or the SIM went away".into()))?
}

/// The state of a SIM the phone holds but does not use.
pub const DISABLED: &str = "disabled";

/// One SIM and its place on the network. The main SIM's is Modem1; Sims1
/// lists every SIM's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModemProps {
    pub state: String,
    pub technology: String,
    pub signal: u8,
    pub operator: String,
    pub roaming: bool,
    pub pin_retries: u32,
    pub sim_slot: u8,
    pub number: String,
    pub attached: bool,
    /// VoLTE: off, registering, registered.
    pub ims: String,
    /// Whether the cellular radio is powered on; false in airplane mode.
    pub radio_powered: bool,
    /// Preferred network mode: 5g, 4g, or 4g-only. Empty until the modem is
    /// up, and on a modem without the choice.
    pub preferred_mode: String,
    /// What the network last refused and when; empty and never for nothing.
    pub last_reject: (String, Moment),
}

impl ModemProps {
    /// A modem coming up, with the SIM in `sim_slot`.
    pub fn starting(sim_slot: u8) -> Self {
        Self {
            state: "starting".into(),
            technology: "none".into(),
            signal: 0,
            operator: String::new(),
            roaming: false,
            pin_retries: 0,
            sim_slot,
            number: String::new(),
            attached: false,
            ims: "off".into(),
            radio_powered: true,
            preferred_mode: String::new(),
            last_reject: (String::new(), Moment::NEVER),
        }
    }

    /// A SIM in `slot` that is not used.
    pub fn disabled(slot: u8) -> Self {
        Self {
            state: DISABLED.into(),
            ..Self::starting(slot)
        }
    }

    /// Whether calls and SMS can go out on it, network permitting.
    fn usable(&self) -> bool {
        matches!(self.state.as_str(), "searching" | "registered")
    }
}

/// The SIMs, and which one calls and messages go out on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SimsProps {
    main: ModemProps,
    other: Option<ModemProps>,
    /// As chosen: 0 for the main SIM.
    call_slot: u8,
    message_slot: u8,
}

impl SimsProps {
    /// By slot.
    fn list(&self) -> Vec<&ModemProps> {
        let mut sims: Vec<_> = std::iter::once(&self.main).chain(&self.other).collect();
        sims.sort_by_key(|sim| sim.sim_slot);
        sims
    }

    fn sim(&self, slot: u8) -> Result<&ModemProps, Error> {
        self.list()
            .into_iter()
            .find(|sim| sim.sim_slot == slot)
            .ok_or_else(|| Error::InvalidArgs(format!("there is no SIM in slot {slot}")))
    }

    /// The chosen slot while its SIM can be used, else the main SIM's.
    fn or_main(&self, chosen: u8) -> u8 {
        match &self.other {
            Some(other) if other.sim_slot == chosen && other.usable() => chosen,
            _ => self.main.sim_slot,
        }
    }

    /// The SIM a call or message goes out on when the caller named `slot`.
    /// Never another one: an error when that SIM cannot be used. The main
    /// SIM's own trouble is the modem's to tell.
    fn named(&self, slot: u8) -> Result<u8, Error> {
        let sim = self.sim(slot)?;
        if slot == self.main.sim_slot || sim.usable() {
            Ok(slot)
        } else {
            Err(Error::NotReady(format!(
                "the SIM in slot {slot} is {}",
                sim.state
            )))
        }
    }

    /// The SIM a message to a conversation goes out on: the one its last
    /// message went over (`last`, 0 for none), else the chosen one.
    fn for_conversation(&self, last: u8) -> u8 {
        if last == self.main.sim_slot || self.or_main(last) == last {
            last
        } else {
            self.or_main(self.message_slot)
        }
    }
}

/// The SIMs as the core last published them, for the interfaces to choose
/// one without asking the core, which may be busy with the network.
type SharedSims = Arc<Mutex<SimsProps>>;

/// Something that happened, and its date.
fn dated((what, when): &(String, Moment)) -> (String, i64) {
    (what.clone(), when.date())
}

fn sim_entry(sim: &ModemProps, main: bool) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("Slot", sim.sim_slot.into()),
        ("Main", main.into()),
        ("State", sim.state.clone().into()),
        ("Technology", sim.technology.clone().into()),
        ("Signal", sim.signal.into()),
        ("Operator", sim.operator.clone().into()),
        ("Roaming", sim.roaming.into()),
        ("PinRetries", sim.pin_retries.into()),
        ("Number", sim.number.clone().into()),
        ("Ims", sim.ims.clone().into()),
        ("LastReject", dated(&sim.last_reject).into()),
    ])
}

fn check_slot(slot: u8) -> Result<(), Error> {
    if SIM_SLOTS.contains(&slot) {
        return Ok(());
    }
    Err(Error::InvalidArgs(format!(
        "slots are {} to {}",
        SIM_SLOTS.start(),
        SIM_SLOTS.end()
    )))
}

fn check_pin(pin: &str) -> Result<(), Error> {
    if (4..=8).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    Err(Error::InvalidArgs("a PIN is 4 to 8 digits".into()))
}

/// Every SIM in the phone. A modem that keeps two SIMs on the network uses
/// both: the main one (Modem1.SimSlot) for mobile data, and either for calls
/// and SMS. On one that runs a single SIM this lists the main one, and the
/// other as `disabled`.
pub struct Sims {
    props: SimsProps,
    shared: SharedSims,
    commands: Sender<Command>,
}

#[interface(name = "org.dmail.Sims1")]
impl Sims {
    /// By slot, each with what Modem1 has for the main SIM: Slot (y), Main
    /// (b), State (s, as Modem1.State, or `disabled` for a SIM in the phone
    /// that is not used), Technology (s), Signal (y), Operator (s), Roaming
    /// (b), PinRetries (u), Number (s), Ims (s), LastReject ((sx)). The main
    /// slot is listed even when empty.
    #[zbus(property)]
    fn sims(&self) -> Vec<HashMap<&'static str, Value<'static>>> {
        let main = self.props.main.sim_slot;
        let sims = self.props.list().into_iter();
        sims.map(|sim| sim_entry(sim, sim.sim_slot == main))
            .collect()
    }

    /// The slot Voice1.Dial calls on: the chosen SIM while it can be used,
    /// else the main one.
    #[zbus(property)]
    fn call_slot(&self) -> u8 {
        self.props.or_main(self.props.call_slot)
    }

    /// The slot new conversations go out on, as CallSlot.
    #[zbus(property)]
    fn message_slot(&self) -> u8 {
        self.props.or_main(self.props.message_slot)
    }

    /// Saved. 0 follows the main SIM, as before any choice.
    async fn set_call_slot(&self, slot: u8) -> Result<(), Error> {
        if slot != 0 {
            check_slot(slot)?;
        }
        ask(&self.commands, |reply| Command::SetCallSlot(slot, reply)).await
    }

    /// Saved. 0 follows the main SIM. A conversation keeps to the SIM its
    /// last message went over.
    async fn set_message_slot(&self, slot: u8) -> Result<(), Error> {
        if slot != 0 {
            check_slot(slot)?;
        }
        ask(&self.commands, |reply| Command::SetMessageSlot(slot, reply)).await
    }

    /// Whether the SIM in this slot is used. Saved. Turning the main SIM off
    /// makes the other one the main SIM; the only SIM stays on. Refused
    /// during a call. NotSupported on a modem that runs one SIM at a time.
    async fn set_enabled(&self, slot: u8, enabled: bool) -> Result<(), Error> {
        self.shared.lock().unwrap().sim(slot)?;
        ask(&self.commands, |reply| {
            Command::SetSimEnabled(slot, enabled, reply)
        })
        .await
    }

    /// One attempt for the SIM in this slot, as Modem1.UnlockPin for the
    /// main one.
    async fn unlock_pin(&self, slot: u8, pin: String) -> Result<(), Error> {
        check_pin(&pin)?;
        self.shared.lock().unwrap().sim(slot)?;
        ask(&self.commands, |reply| Command::UnlockPin(slot, pin, reply)).await
    }
}

pub struct Modem {
    props: ModemProps,
    commands: Sender<Command>,
}

#[interface(name = "org.dmail.Modem1")]
impl Modem {
    /// off, starting, no-sim, locked, searching, registered or failed.
    #[zbus(property)]
    fn state(&self) -> String {
        self.props.state.clone()
    }

    /// none, 2g, 3g, 4g or 5g.
    #[zbus(property)]
    fn technology(&self) -> String {
        self.props.technology.clone()
    }

    /// 0 to 100.
    #[zbus(property)]
    fn signal(&self) -> u8 {
        self.props.signal
    }

    #[zbus(property)]
    fn operator(&self) -> String {
        self.props.operator.clone()
    }

    #[zbus(property)]
    fn roaming(&self) -> bool {
        self.props.roaming
    }

    #[zbus(property)]
    fn pin_retries(&self) -> u32 {
        self.props.pin_retries
    }

    /// The slot of the main SIM, which carries mobile data, 1-based. The
    /// chosen one while it holds a SIM, else the other. All of Modem1 is
    /// about this SIM; Sims1 has the other one too.
    #[zbus(property)]
    fn sim_slot(&self) -> u8 {
        self.props.sim_slot
    }

    /// The SIM's own number as the SIM holds it; empty when it holds none
    /// or is not open.
    #[zbus(property)]
    fn number(&self) -> String {
        self.props.number.clone()
    }

    /// Registered with packet service attached: mobile data can start.
    #[zbus(property)]
    fn attached(&self) -> bool {
        self.props.attached
    }

    /// VoLTE: off, registering, registered. Off on a phone without it.
    #[zbus(property)]
    fn ims(&self) -> String {
        self.props.ims.clone()
    }

    /// Whether the cellular radio is powered on; false in airplane mode.
    #[zbus(property)]
    fn radio_powered(&self) -> bool {
        self.props.radio_powered
    }

    /// Preferred cellular mode: `5g`, `4g`, or `4g-only`. Empty until the
    /// modem is up, and on a modem without the choice.
    #[zbus(property)]
    fn preferred_mode(&self) -> String {
        self.props.preferred_mode.clone()
    }

    /// The last registration the network refused, in words, and when (Unix
    /// time); empty and 0 while there was none. Kept when the modem starts
    /// over.
    #[zbus(property)]
    fn last_reject(&self) -> (String, i64) {
        dated(&self.props.last_reject)
    }

    /// One attempt. The PIN is never stored.
    async fn unlock_pin(&self, pin: String) -> Result<(), Error> {
        check_pin(&pin)?;
        let slot = self.props.sim_slot;
        ask(&self.commands, |reply| Command::UnlockPin(slot, pin, reply)).await
    }

    /// Saved; mobile data moves to that slot's SIM at once. NotReady when
    /// the slot holds none, or during a call.
    async fn set_sim_slot(&self, slot: u8) -> Result<(), Error> {
        check_slot(slot)?;
        ask(&self.commands, |reply| Command::SetSimSlot(slot, reply)).await
    }

    /// Turns the cellular radio off (airplane mode) or back on. Saved across
    /// restarts.
    async fn set_radio_power(&self, powered: bool) -> Result<(), Error> {
        ask(&self.commands, |reply| {
            Command::SetRadioPower(powered, reply)
        })
        .await
    }

    /// Selects preferred cellular RAT mode: `"5g"` (or `"auto"`), `"4g"`, or
    /// `"4g-only"`, which leaves no calls while VoLTE is not registered.
    /// Saved across restarts. Refused during a call.
    async fn set_preferred_mode(&self, mode: String) -> Result<(), Error> {
        let Some(parsed) = crate::network::PreferredMode::parse(&mode) else {
            return Err(Error::InvalidArgs(
                "mode must be \"5g\", \"4g\", or \"4g-only\"".into(),
            ));
        };
        ask(&self.commands, |reply| {
            Command::SetPreferredMode(parsed.as_str().into(), reply)
        })
        .await
    }

    /// Turns the radio off and on, which ends calls and data for a few
    /// seconds. The modem registers anew and forgets a domain the network
    /// refused. Refused during a call.
    async fn restart_radio(&self) -> Result<(), Error> {
        ask(&self.commands, Command::RestartRadio).await
    }

    /// Starts the modem over: the phone's modem-setup, then the SIM, the
    /// network and data, as when dmail starts. Also the way out of `failed`.
    /// Refused during a call.
    async fn restart(&self) -> Result<(), Error> {
        ask(&self.commands, Command::Restart).await
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataProps {
    pub enabled: bool,
    pub state: String,
    pub interface: String,
    pub apn: String,
    pub address: String,
    pub dns: Vec<String>,
    pub mtu: u32,
    pub since: Moment,
    pub retry_at: Moment,
    pub drops: u32,
    pub last_failure: (String, Moment),
}

impl DataProps {
    /// What belongs to a running session goes when it does.
    pub fn end_session(&mut self) {
        self.interface.clear();
        self.address.clear();
        self.dns.clear();
        self.mtu = 0;
        self.since = Moment::NEVER;
    }
}

pub struct Data {
    props: DataProps,
    commands: Sender<Command>,
}

#[interface(name = "org.dmail.Data1")]
impl Data {
    #[zbus(property)]
    fn enabled(&self) -> bool {
        self.props.enabled
    }

    /// off, connecting, connected or failed.
    #[zbus(property)]
    fn state(&self) -> String {
        self.props.state.clone()
    }

    #[zbus(property)]
    fn interface(&self) -> String {
        self.props.interface.clone()
    }

    /// The APN in use or being tried; empty before the first try.
    #[zbus(property)]
    fn apn(&self) -> String {
        self.props.apn.clone()
    }

    /// The session's IPv4 address with its prefix length, "10.0.0.2/30";
    /// empty unless connected.
    #[zbus(property)]
    fn address(&self) -> String {
        self.props.address.clone()
    }

    /// The carrier's DNS servers for the session.
    #[zbus(property)]
    fn dns(&self) -> Vec<String> {
        self.props.dns.clone()
    }

    #[zbus(property)]
    fn mtu(&self) -> u32 {
        self.props.mtu
    }

    /// When the session came up (Unix time); 0 unless connected.
    #[zbus(property)]
    fn since(&self) -> i64 {
        self.props.since.date()
    }

    /// When dmail tries again (Unix time); 0 while no try is waiting.
    #[zbus(property)]
    fn retry_at(&self) -> i64 {
        self.props.retry_at.date()
    }

    /// Sessions the network ended since dmail started.
    #[zbus(property)]
    fn drops(&self) -> u32 {
        self.props.drops
    }

    /// Why the last session ended or failed to start, and when (Unix time);
    /// empty and 0 while none did.
    #[zbus(property)]
    fn last_failure(&self) -> (String, i64) {
        dated(&self.props.last_failure)
    }

    async fn set_enabled(&self, enabled: bool) -> Result<(), Error> {
        ask(&self.commands, |reply| Command::SetData(enabled, reply)).await
    }

    /// Ends the session and starts a new one at once, also after the
    /// network refused packet service. Mobile data must be on.
    async fn reconnect(&self) -> Result<(), Error> {
        ask(&self.commands, Command::Reconnect).await
    }
}

pub struct Messages {
    store: Arc<Mutex<Store>>,
    sims: SharedSims,
    commands: Sender<Command>,
    delivery_reports: bool,
}

fn store_error(e: rusqlite::Error) -> Error {
    Error::Failed(format!("message store: {e}"))
}

/// `before` as the store takes it: 0 means the newest.
fn before_or_newest(before: i64) -> i64 {
    if before <= 0 { i64::MAX } else { before }
}

impl Messages {
    /// The SIM a message to `peer` goes out on.
    fn slot_for(&self, peer: &str) -> Result<u8, Error> {
        let last = self
            .store
            .lock()
            .unwrap()
            .last_slot(peer)
            .map_err(store_error)?;
        Ok(self.sims.lock().unwrap().for_conversation(last))
    }

    async fn send_on(&self, slot: u8, peer: String, text: String) -> Result<u64, Error> {
        if text.is_empty() {
            return Err(Error::InvalidArgs("empty message".into()));
        }
        pdu::encode_submit(&peer, &text, 0, false)
            .map_err(|e| Error::InvalidArgs(format!("{e:?}")))?;
        let id = {
            let mut store = self.store.lock().unwrap();
            if store.is_locked() {
                return Err(Error::NotReady(
                    "the phone is locked: messages send after the PIN".into(),
                ));
            }
            store
                .add_outgoing(&peer, &text, slot, now())
                .map_err(store_error)?
        };
        self.commands
            .send(Command::Send(id))
            .await
            .map_err(|_| Error::Failed("dmail is stopping".into()))?;
        Ok(id)
    }
}

#[interface(name = "org.dmail.Messages1")]
impl Messages {
    /// Whether Send asks the network for a status report on every part.
    #[zbus(property)]
    fn delivery_reports(&self) -> bool {
        self.delivery_reports
    }

    /// Saved; applies to messages sent from then on.
    async fn set_delivery_reports(&self, enabled: bool) -> Result<(), Error> {
        ask(&self.commands, |reply| {
            Command::SetDeliveryReports(enabled, reply)
        })
        .await
    }

    /// Peer; the last message's text, time and whether it was outgoing; the
    /// unread count. Newest first, archived conversations left out.
    fn list_conversations(&self) -> Result<Vec<Conversation>, Error> {
        self.store
            .lock()
            .unwrap()
            .conversations(false)
            .map_err(store_error)
    }

    /// The archived conversations, as ListConversations lists the others.
    fn list_archived_conversations(&self) -> Result<Vec<Conversation>, Error> {
        self.store
            .lock()
            .unwrap()
            .conversations(true)
            .map_err(store_error)
    }

    /// Id, outgoing, text, time, state; newest first, older than `before`
    /// (0 for the newest).
    fn list_messages(&self, peer: String, before: i64, limit: u32) -> Result<Vec<Entry>, Error> {
        self.store
            .lock()
            .unwrap()
            .messages(&peer, before_or_newest(before), limit)
            .map_err(store_error)
    }

    /// The slot of the SIM each message ListMessages gives for the same
    /// arguments went over: id, slot; 0 where that was not kept.
    fn list_message_slots(
        &self,
        peer: String,
        before: i64,
        limit: u32,
    ) -> Result<Vec<SlotRow>, Error> {
        self.store
            .lock()
            .unwrap()
            .message_slots(&peer, before_or_newest(before), limit)
            .map_err(store_error)
    }

    /// Stores the message as `sending` and returns its id; MessageChanged
    /// follows with `sent` or `failed`, and with delivery reports on, later
    /// `delivered`, `undelivered` or `expired`. It goes out on the SIM
    /// SendSlot names.
    async fn send(&self, peer: String, text: String) -> Result<u64, Error> {
        let slot = self.slot_for(&peer)?;
        self.send_on(slot, peer, text).await
    }

    /// Send on the SIM in `slot`, and no other: NotReady when it cannot be
    /// used.
    async fn send_from(&self, slot: u8, peer: String, text: String) -> Result<u64, Error> {
        let slot = self.sims.lock().unwrap().named(slot)?;
        self.send_on(slot, peer, text).await
    }

    /// The slot Send uses for `peer`: the SIM the conversation's last
    /// message went over while it can be used, else Sims1.MessageSlot.
    fn send_slot(&self, peer: String) -> Result<u8, Error> {
        self.slot_for(&peer)
    }

    /// ConversationRead follows, so the notification can go.
    async fn mark_read(
        &self,
        peer: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let peer = self
            .store
            .lock()
            .unwrap()
            .mark_read(&peer)
            .map_err(store_error)?;
        Self::conversation_read(&emitter, &peer).await?;
        Ok(())
    }

    fn delete(&self, id: u64) -> Result<(), Error> {
        let store = self.store.lock().unwrap();
        match store.delete(id).map_err(store_error)? {
            true => {
                crate::mms::sweep(&store, &crate::mms::dir());
                Ok(())
            }
            false => Err(Error::InvalidArgs(format!("no message {id}"))),
        }
    }

    /// A message's attachments (an MMS's pictures and the like), in order:
    /// content type, file name as the sender gave it, size.
    fn list_parts(&self, id: u64) -> Result<Vec<(String, String, u64)>, Error> {
        let parts = self.store.lock().unwrap().parts(id).map_err(store_error)?;
        Ok(parts
            .into_iter()
            .map(|(t, name, _, size)| (t, name, size))
            .collect())
    }

    /// Every attachment in a conversation, for showing it whole: message id,
    /// index (as ListParts counts), content type, file name, size.
    fn list_conversation_parts(
        &self,
        peer: String,
    ) -> Result<Vec<crate::sms::store::PartRow>, Error> {
        self.store
            .lock()
            .unwrap()
            .conversation_parts(&peer)
            .map_err(store_error)
    }

    /// The attachment at `index` in ListParts, opened read-only.
    fn open_part(&self, id: u64, index: u32) -> Result<zbus::zvariant::OwnedFd, Error> {
        use std::os::unix::fs::OpenOptionsExt;
        let parts = self.store.lock().unwrap().parts(id).map_err(store_error)?;
        let (_, _, path, _) = parts
            .into_iter()
            .nth(index as usize)
            .ok_or_else(|| Error::InvalidArgs(format!("no part {index} of message {id}")))?;
        let path = std::path::PathBuf::from(path);
        if !path.starts_with(crate::mms::dir()) {
            return Err(Error::Failed("part outside the MMS directory".into()));
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| Error::Failed(format!("part {index} of message {id}: {e}")))?;
        Ok(std::os::fd::OwnedFd::from(file).into())
    }

    /// Deletes every message with `peer`; ConversationDeleted follows.
    async fn delete_conversation(
        &self,
        peer: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let deleted = {
            let mut store = self.store.lock().unwrap();
            let deleted = store.delete_conversation(&peer).map_err(store_error)?;
            crate::mms::sweep(&store, &crate::mms::dir());
            deleted
        };
        let peer = deleted.ok_or_else(|| Error::InvalidArgs(format!("no conversation {peer}")))?;
        Self::conversation_deleted(&emitter, &peer).await?;
        Ok(())
    }

    /// ConversationArchived follows. A new message in an archived
    /// conversation brings it back.
    async fn set_archived(
        &self,
        peer: String,
        archived: bool,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let changed = self
            .store
            .lock()
            .unwrap()
            .set_archived(&peer, archived)
            .map_err(store_error)?;
        let peer = changed.ok_or_else(|| Error::InvalidArgs(format!("no conversation {peer}")))?;
        Self::conversation_archived(&emitter, &peer, archived).await?;
        Ok(())
    }

    /// Messages with, for each word of `text`, a word starting with it:
    /// peer, then id, outgoing, text, time, state. Newest first.
    fn search(&self, text: String, limit: u32) -> Result<Vec<Found>, Error> {
        self.store
            .lock()
            .unwrap()
            .search(&text, limit)
            .map_err(store_error)
    }

    /// Messages from this number, or sender name, are still received, but go
    /// to the blocked folder: no conversation, no MessageReceived. Numbers
    /// match on their last 9 digits, as conversations do. BlockedChanged
    /// follows.
    async fn block(
        &self,
        number: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        if number.is_empty() {
            return Err(Error::InvalidArgs("empty number".into()));
        }
        self.store
            .lock()
            .unwrap()
            .block(&number)
            .map_err(store_error)?;
        Self::blocked_changed(&emitter).await?;
        Ok(())
    }

    /// Removes every blocked entry that matches `number`; what it sent goes
    /// back to its conversation, read. BlockedChanged follows.
    async fn unblock(
        &self,
        number: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        self.store
            .lock()
            .unwrap()
            .unblock(&number)
            .map_err(store_error)?;
        Self::blocked_changed(&emitter).await?;
        Ok(())
    }

    fn list_blocked(&self) -> Result<Vec<String>, Error> {
        self.store.lock().unwrap().blocked().map_err(store_error)
    }

    /// The blocked folder: id, sender, text, time; newest first, older than
    /// `before` (0 for the newest). Delete takes these ids too.
    fn list_blocked_messages(&self, before: i64, limit: u32) -> Result<Vec<Blocked>, Error> {
        self.store
            .lock()
            .unwrap()
            .blocked_messages(before_or_newest(before), limit)
            .map_err(store_error)
    }

    #[zbus(signal)]
    pub async fn message_received(
        emitter: &SignalEmitter<'_>,
        id: u64,
        peer: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn message_changed(
        emitter: &SignalEmitter<'_>,
        id: u64,
        state: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn conversation_read(emitter: &SignalEmitter<'_>, peer: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn conversation_deleted(emitter: &SignalEmitter<'_>, peer: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn conversation_archived(
        emitter: &SignalEmitter<'_>,
        peer: &str,
        archived: bool,
    ) -> zbus::Result<()>;

    /// The block list changed.
    #[zbus(signal)]
    async fn blocked_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Id, number (empty when withheld), direction (`in` or `out`), state, and
/// when it connected (never until then).
pub type Call = (u8, String, String, String, Moment);

pub struct Voice {
    calls: Vec<Call>,
    /// The slot of the SIM each call is on.
    slots: HashMap<u8, u8>,
    sims: SharedSims,
    commands: Sender<Command>,
    store: Arc<Mutex<Store>>,
}

impl Voice {
    async fn dial_on(&self, slot: u8, number: String) -> Result<u8, Error> {
        let dialable = |b: u8| b.is_ascii_digit() || b"+*#".contains(&b);
        if number.is_empty() || !number.bytes().all(dialable) {
            return Err(Error::InvalidArgs("a number is digits, +, * and #".into()));
        }
        ask(&self.commands, |reply| Command::Dial(slot, number, reply)).await
    }
}

#[interface(name = "org.dmail.Voice1")]
impl Voice {
    /// Id, number (empty when withheld), direction (`in` or `out`), state, and
    /// the Unix time it connected (0 until then). States: dialing, alerting,
    /// incoming, waiting, active, held, ending. Ended calls leave the list.
    #[zbus(property)]
    fn calls(&self) -> Vec<(u8, String, String, String, i64)> {
        let row = |(id, number, direction, state, connected): Call| {
            (id, number, direction, state, connected.date())
        };
        self.calls.iter().cloned().map(row).collect()
    }

    /// The slot of the SIM each call is on, by the call's id. Announced just
    /// before Calls.
    #[zbus(property)]
    fn call_slots(&self) -> HashMap<u8, u8> {
        self.slots.clone()
    }

    /// Calls on the SIM Sims1.CallSlot names. Returns the new call's id.
    async fn dial(&self, number: String) -> Result<u8, Error> {
        let slot = {
            let sims = self.sims.lock().unwrap();
            sims.or_main(sims.call_slot)
        };
        self.dial_on(slot, number).await
    }

    /// Dial on the SIM in `slot`, and no other: NotReady when it cannot be
    /// used.
    async fn dial_from(&self, slot: u8, number: String) -> Result<u8, Error> {
        let slot = self.sims.lock().unwrap().named(slot)?;
        self.dial_on(slot, number).await
    }

    async fn answer(&self, id: u8) -> Result<(), Error> {
        ask(&self.commands, |reply| Command::Answer(id, reply)).await
    }

    /// Ends a call, or turns down an incoming one.
    async fn hangup(&self, id: u8) -> Result<(), Error> {
        ask(&self.commands, |reply| Command::Hangup(id, reply)).await
    }

    /// Plays the digits to the other side; returns once they have sounded.
    async fn send_dtmf(&self, id: u8, digits: String) -> Result<(), Error> {
        let tone = |b: u8| b.is_ascii_digit() || b"*#".contains(&b);
        if digits.is_empty() || !digits.bytes().all(tone) {
            return Err(Error::InvalidArgs("DTMF digits are 0 to 9, * and #".into()));
        }
        ask(&self.commands, |reply| Command::SendDtmf(id, digits, reply)).await
    }

    /// Puts an active call on hold. Returns once the modem has taken the
    /// request; the call shows held when the network has done it.
    async fn hold(&self, id: u8) -> Result<(), Error> {
        ask(&self.commands, |reply| Command::Hold(id, true, reply)).await
    }

    /// Takes a held call off hold, as Hold.
    async fn resume(&self, id: u8) -> Result<(), Error> {
        ask(&self.commands, |reply| Command::Hold(id, false, reply)).await
    }

    /// Up to `limit` calls of the log with ids below `before` (0 for the
    /// newest), newest first: id, number (empty when withheld), direction
    /// (`in` or `out`), outcome (answered, missed, declined, unanswered), and
    /// the Unix times it started, connected (0 if it never did) and ended.
    fn list_call_log(&self, before: u64, limit: u32) -> Result<Vec<LoggedCall>, Error> {
        self.store
            .lock()
            .unwrap()
            .call_log(before, limit)
            .map_err(store_error)
    }

    /// The slot of the SIM each call ListCallLog gives for the same
    /// arguments was on: id, slot; 0 where that was not kept.
    fn list_call_log_slots(&self, before: u64, limit: u32) -> Result<Vec<SlotRow>, Error> {
        self.store
            .lock()
            .unwrap()
            .call_log_slots(before, limit)
            .map_err(store_error)
    }

    /// Takes a call off the log; CallLogDeleted follows.
    async fn delete_logged_call(
        &self,
        id: u64,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let deleted = self
            .store
            .lock()
            .unwrap()
            .delete_logged_call(id)
            .map_err(store_error)?;
        if !deleted {
            return Err(Error::InvalidArgs(format!("no logged call {id}")));
        }
        Self::call_log_deleted(&emitter, id).await?;
        Ok(())
    }

    /// A call that ended went into the log under `id`.
    #[zbus(signal)]
    pub async fn call_logged(emitter: &SignalEmitter<'_>, id: u64) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn call_log_deleted(emitter: &SignalEmitter<'_>, id: u64) -> zbus::Result<()>;

    /// A call left the list. `connected` is 0 for a call never answered: an
    /// incoming one was missed or turned down.
    #[zbus(signal)]
    pub async fn call_ended(
        emitter: &SignalEmitter<'_>,
        id: u8,
        number: &str,
        direction: &str,
        connected: i64,
    ) -> zbus::Result<()>;
}

/// The contacts on the open SIMs, the main SIM's first: names with one
/// number each. They live on the SIMs only; dmail keeps no copy on the
/// phone.
pub struct Contacts {
    commands: Sender<Command>,
}

impl Contacts {
    async fn save(&self, id: Option<u32>, name: String, number: String) -> Result<u32, Error> {
        ask(&self.commands, |reply| {
            Command::Contacts(Request::Save(id, name, number, reply))
        })
        .await
    }
}

#[interface(name = "org.dmail.Contacts1")]
impl Contacts {
    /// Id, name and number of each contact, and how many the SIMs have room
    /// for: 0 on ones without a phone book. Right after the SIM opens it
    /// waits for the reading, seconds. NotReady without an open SIM.
    #[zbus(out_args("contacts", "capacity"))]
    async fn list(&self) -> Result<Listing, Error> {
        ask(&self.commands, |reply| {
            Command::Contacts(Request::List(reply))
        })
        .await
    }

    /// Goes on the main SIM. Returns the new contact's id; Changed follows. TooLong when the name
    /// or the number does not fit, Full when no contact does.
    async fn add(&self, name: String, number: String) -> Result<u32, Error> {
        self.save(None, name, number).await
    }

    /// Changed follows. TooLong as for Add, Failed when there is no `id`.
    async fn update(&self, id: u32, name: String, number: String) -> Result<(), Error> {
        self.save(Some(id), name, number).await.map(drop)
    }

    /// Changed follows.
    async fn delete(&self, id: u32) -> Result<(), Error> {
        ask(&self.commands, |reply| {
            Command::Contacts(Request::Delete(id, reply))
        })
        .await
    }

    /// A contact changed, or another SIM, or none, is open.
    #[zbus(signal)]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// A fix as Location1 publishes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fix {
    pub latitude: f64,
    pub longitude: f64,
    /// Metres, radius of 68% confidence.
    pub accuracy: f64,
    /// Metres, one standard deviation (68%), as all three below.
    pub vertical_accuracy: Option<f64>,
    /// Metres a second.
    pub speed_accuracy: Option<f64>,
    /// Degrees.
    pub heading_accuracy: Option<f64>,
    /// Metres above the WGS 84 ellipsoid.
    pub altitude: Option<f64>,
    /// Metres a second.
    pub speed: Option<f64>,
    /// Degrees from true north.
    pub heading: Option<f64>,
    /// Unix milliseconds.
    pub time: i64,
}

/// One signal of a satellite, as `Satellites` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Satellite {
    /// gps, glonass, galileo, beidou, qzss, sbas, navic.
    pub system: &'static str,
    /// Its number within the constellation.
    pub number: u16,
    /// The band, such as L1 C/A or E5a; empty when unknown.
    pub band: &'static str,
    /// Carrier frequency, Hz.
    pub frequency: Option<f64>,
    /// dB-Hz, while heard.
    pub cn0: Option<f64>,
    /// Degrees.
    pub elevation: Option<f64>,
    pub azimuth: Option<f64>,
    pub tracked: bool,
    pub used: bool,
    pub ephemeris: bool,
    pub almanac: bool,
}

pub type SatelliteEntry = (
    String,
    u16,
    String,
    f64,
    f64,
    f64,
    f64,
    bool,
    bool,
    bool,
    bool,
);

#[derive(Clone, Debug, PartialEq)]
pub struct LocationProps {
    /// off, searching, fixed, unavailable.
    pub state: String,
    pub fix: Option<Fix>,
    pub satellites_used: u32,
    pub satellites_tracked: u32,
    pub satellites: Vec<Satellite>,
}

impl LocationProps {
    pub fn with_state(state: &str) -> Self {
        Self {
            state: state.into(),
            fix: None,
            satellites_used: 0,
            satellites_tracked: 0,
            satellites: Vec::new(),
        }
    }
}

pub type Position = (f64, f64, f64, f64, f64, f64, i64);

pub struct Location {
    props: LocationProps,
    commands: Sender<Command>,
    wifi_location: bool,
}

fn sender(header: &Header<'_>) -> Result<String, Error> {
    header
        .sender()
        .map(|s| s.to_string())
        .ok_or_else(|| Error::InvalidArgs("no sender".into()))
}

#[interface(name = "org.dmail.Location1")]
impl Location {
    /// off: nobody asks; searching: no fix yet; fixed: Position is current;
    /// unavailable: the modem has no GNSS engine or failed, or the GNSS
    /// receiver's firmware is missing.
    #[zbus(property)]
    fn state(&self) -> String {
        self.props.state.clone()
    }

    /// Latitude and longitude in degrees, accuracy in metres, altitude above
    /// the WGS 84 ellipsoid in metres, speed in metres a second, heading in
    /// degrees from true north, and the fix's Unix time in milliseconds.
    /// NaN for what the fix lacks; all NaN and 0 before the first fix.
    #[zbus(property)]
    fn position(&self) -> Position {
        let Some(f) = &self.props.fix else {
            return (
                f64::NAN,
                f64::NAN,
                f64::NAN,
                f64::NAN,
                f64::NAN,
                f64::NAN,
                0,
            );
        };
        let or_nan = |v: Option<f64>| v.unwrap_or(f64::NAN);
        (
            f.latitude,
            f.longitude,
            f.accuracy,
            or_nan(f.altitude),
            or_nan(f.speed),
            or_nan(f.heading),
            f.time,
        )
    }

    /// Vertical, speed and heading accuracy of the fix in Position: metres,
    /// metres a second and degrees, one standard deviation. NaN for what
    /// the fix lacks.
    #[zbus(property)]
    fn accuracies(&self) -> (f64, f64, f64) {
        let fix = self.props.fix.as_ref();
        let or_nan = |v: Option<f64>| v.unwrap_or(f64::NAN);
        (
            or_nan(fix.and_then(|f| f.vertical_accuracy)),
            or_nan(fix.and_then(|f| f.speed_accuracy)),
            or_nan(fix.and_then(|f| f.heading_accuracy)),
        )
    }

    /// Every signal the engine lists, one entry for each satellite and
    /// band: constellation, number within it, band, carrier frequency (Hz),
    /// C/N0 (dB-Hz), elevation, azimuth (degrees), tracked, used in the last
    /// fix, has ephemeris, has almanac. NaN for what is unknown; C/N0 NaN
    /// while not heard.
    #[zbus(property)]
    fn satellites(&self) -> Vec<SatelliteEntry> {
        let or_nan = |v: Option<f64>| v.unwrap_or(f64::NAN);
        self.props
            .satellites
            .iter()
            .map(|s| {
                (
                    s.system.to_owned(),
                    s.number,
                    s.band.to_owned(),
                    or_nan(s.frequency),
                    or_nan(s.cn0),
                    or_nan(s.elevation),
                    or_nan(s.azimuth),
                    s.tracked,
                    s.used,
                    s.ephemeris,
                    s.almanac,
                )
            })
            .collect()
    }

    /// Satellites the last fix used.
    #[zbus(property)]
    fn satellites_used(&self) -> u32 {
        self.props.satellites_used
    }

    /// Satellites the engine hears now; it searches for more while 0.
    #[zbus(property)]
    fn satellites_tracked(&self) -> u32 {
        self.props.satellites_tracked
    }

    /// The caller wants location until Stop or until it leaves the bus. The
    /// engine runs while anyone wants it.
    async fn start(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        let name = sender(&header)?;
        ask(&self.commands, |reply| Command::LocationStart(name, reply)).await
    }

    async fn stop(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        let name = sender(&header)?;
        ask(&self.commands, |reply| Command::LocationStop(name, reply)).await
    }

    /// Whether GeoClue may send the access points around the phone to an
    /// online service (Positon) for a position in seconds. Off by default.
    #[zbus(property)]
    fn wifi_location(&self) -> bool {
        self.wifi_location
    }

    /// Saved; GeoClue restarts with it if it runs.
    async fn set_wifi_location(
        &mut self,
        enabled: bool,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let failed = |e: std::io::Error| Error::Failed(format!("Wi-Fi location: {e}"));
        config::save(
            Path::new(config::STATE_DIR),
            config::WIFI_LOCATION,
            enabled.into(),
        )
        .map_err(failed)?;
        geoclue::apply(conn, enabled).await.map_err(failed)?;
        if self.wifi_location != enabled {
            self.wifi_location = enabled;
            self.wifi_location_changed(&emitter).await?;
        }
        Ok(())
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What the core hands the publisher, in the order it happened.
enum Out {
    Modem(ModemProps),
    Sims(SimsProps),
    Data(DataProps),
    Calls(Vec<Call>, HashMap<u8, u8>),
    DeliveryReports(bool),
    MessageReceived(u64, String),
    MessageChanged(u64, String),
    CallEnded(Call),
    CallLogged(u64),
    ContactsChanged,
    Location(LocationProps),
    /// The clock was set: every date is another one now.
    ClockSet,
}

/// The core's handle on the interfaces: serves them and publishes changes.
///
/// zbus keeps an interface locked while one of its methods waits for the
/// core's answer, so the core never takes an interface's lock itself: it
/// hands every change to one publisher task, which applies them in order
/// once the lock is free. It keeps what it last handed over, to read back.
#[derive(Clone)]
pub struct Bus {
    conn: Connection,
    out: Sender<Out>,
    sims: SharedSims,
    data: Rc<RefCell<DataProps>>,
    location: Rc<RefCell<LocationProps>>,
    /// A GNSS receiver of its own publishes Location1, not the modem.
    chip_location: Rc<Cell<bool>>,
}

impl Bus {
    pub async fn serve(
        ex: &LocalExecutor<'static>,
        commands: Sender<Command>,
        store: Arc<Mutex<Store>>,
        settings: Settings,
    ) -> zbus::Result<Self> {
        let mut modem = ModemProps::starting(settings.sim_slot);
        modem.radio_powered = settings.radio_enabled;
        if !settings.radio_enabled {
            modem.state = "off".into();
        }
        let data = DataProps {
            enabled: settings.data_enabled,
            state: if settings.data_enabled {
                "connecting"
            } else {
                "off"
            }
            .into(),
            ..DataProps::default()
        };
        let location = LocationProps::with_state("off");
        let sims = SimsProps {
            main: modem.clone(),
            other: None,
            call_slot: settings.call_slot,
            message_slot: settings.message_slot,
        };
        let shared = Arc::new(Mutex::new(sims.clone()));
        let conn = zbus::connection::Builder::system()?
            .serve_at(
                PATH,
                Modem {
                    props: modem,
                    commands: commands.clone(),
                },
            )?
            .serve_at(
                PATH,
                Sims {
                    props: sims,
                    shared: shared.clone(),
                    commands: commands.clone(),
                },
            )?
            .serve_at(
                PATH,
                Data {
                    props: data.clone(),
                    commands: commands.clone(),
                },
            )?
            .serve_at(
                PATH,
                Messages {
                    store: store.clone(),
                    sims: shared.clone(),
                    commands: commands.clone(),
                    delivery_reports: settings.delivery_reports,
                },
            )?
            .serve_at(
                PATH,
                Voice {
                    calls: Vec::new(),
                    slots: HashMap::new(),
                    sims: shared.clone(),
                    commands: commands.clone(),
                    store,
                },
            )?
            .serve_at(
                PATH,
                Contacts {
                    commands: commands.clone(),
                },
            )?
            .serve_at(
                PATH,
                Location {
                    props: location.clone(),
                    commands: commands.clone(),
                    wifi_location: settings.wifi_location,
                },
            )?
            .name(NAME)?
            .build()
            .await?;
        let (out, changes) = async_channel::unbounded();
        ex.spawn(publish(conn.clone(), changes)).detach();
        ex.spawn(follow_clock(out.clone())).detach();
        ex.spawn(follow_names(conn.clone(), commands)).detach();
        Ok(Self {
            conn,
            out,
            sims: shared,
            data: Rc::new(RefCell::new(data)),
            location: Rc::new(RefCell::new(location)),
            chip_location: Rc::default(),
        })
    }

    fn send(&self, out: Out) {
        // Closed only once dmail stops.
        let _ = self.out.try_send(out);
    }

    /// Sets the main SIM's properties, on Modem1 and Sims1, announcing the
    /// ones that changed.
    pub fn publish_modem(&self, p: &ModemProps) {
        if self.update_sims(|sims| sims.main = p.clone()) {
            self.send(Out::Modem(p.clone()));
        }
    }

    /// Sets the other SIM's properties on Sims1; None when there is none.
    pub fn publish_other_sim(&self, p: Option<&ModemProps>) {
        self.update_sims(|sims| sims.other = p.cloned());
    }

    /// Sets the chosen SIMs for calls and new conversations; 0 for the main
    /// one.
    pub fn publish_slots(&self, call: u8, message: u8) {
        self.update_sims(|sims| {
            sims.call_slot = call;
            sims.message_slot = message;
        });
    }

    /// Whether anything changed.
    fn update_sims(&self, change: impl FnOnce(&mut SimsProps)) -> bool {
        let mut sims = self.sims.lock().unwrap();
        let old = sims.clone();
        change(&mut sims);
        let changed = *sims != old;
        if changed {
            self.send(Out::Sims(sims.clone()));
        }
        changed
    }

    /// Modem1.LastReject as last published.
    pub fn last_reject(&self) -> (String, Moment) {
        self.sims.lock().unwrap().main.last_reject.clone()
    }

    /// Changes the Data1 properties, announcing the ones that changed.
    pub fn update_data(&self, change: impl FnOnce(&mut DataProps)) {
        let mut data = self.data.borrow_mut();
        let old = data.clone();
        change(&mut data);
        if *data != old {
            self.send(Out::Data(data.clone()));
        }
    }

    /// The system bus connection, for talking to other services.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Sets Messages1.DeliveryReports, announcing a change.
    pub fn publish_delivery_reports(&self, enabled: bool) {
        self.send(Out::DeliveryReports(enabled));
    }

    pub fn message_received(&self, id: u64, peer: &str) {
        self.send(Out::MessageReceived(id, peer.into()));
    }

    pub fn message_changed(&self, id: u64, state: &str) {
        self.send(Out::MessageChanged(id, state.into()));
    }

    /// Sets Voice1.Calls, each with its SIM's slot, announcing a change.
    pub fn publish_calls(&self, calls: Vec<(Call, u8)>) {
        let slots = calls.iter().map(|(call, slot)| (call.0, *slot)).collect();
        let calls = calls.into_iter().map(|(call, _)| call).collect();
        self.send(Out::Calls(calls, slots));
    }

    pub fn call_ended(&self, c: &Call) {
        self.send(Out::CallEnded(c.clone()));
    }

    pub fn call_logged(&self, id: u64) {
        self.send(Out::CallLogged(id));
    }

    pub fn contacts_changed(&self) {
        self.send(Out::ContactsChanged);
    }

    /// Changes the Location1 properties, announcing the ones that changed;
    /// nothing once a GNSS receiver of its own took them over.
    pub fn update_location(&self, change: impl FnOnce(&mut LocationProps)) {
        if !self.chip_location.get() {
            self.set_location(change);
        }
    }

    /// From now on Location1 is the GNSS receiver's (`bcm`), which changes
    /// it with `update_chip_location`.
    pub fn take_location(&self) {
        self.chip_location.set(true);
    }

    pub fn update_chip_location(&self, change: impl FnOnce(&mut LocationProps)) {
        self.set_location(change);
    }

    fn set_location(&self, change: impl FnOnce(&mut LocationProps)) {
        let mut location = self.location.borrow_mut();
        let old = location.clone();
        change(&mut location);
        if *location != old {
            self.send(Out::Location(location.clone()));
        }
    }
}

/// Tells the core about every client that leaves the bus, so it can let go of
/// what the client asked for.
async fn follow_names(conn: Connection, commands: Sender<Command>) {
    let stream = async {
        let proxy = zbus::fdo::DBusProxy::new(&conn).await?;
        proxy.receive_name_owner_changed().await
    };
    let mut changes = match stream.await {
        Ok(changes) => changes,
        Err(e) => {
            eprintln!("dmail: following bus names: {e}");
            return;
        }
    };
    while let Some(change) = changes.next().await {
        let Ok(args) = change.args() else {
            continue;
        };
        if args.new_owner().is_none() && args.name().starts_with(':') {
            let name = args.name().to_string();
            if commands.send(Command::NameLost(name)).await.is_err() {
                return;
            }
        }
    }
}

/// Has the dates given out again whenever the clock is set: clients keep the
/// last ones they were told.
async fn follow_clock(out: Sender<Out>) {
    let follow = async {
        let mut clock = ClockWatch::new()?;
        loop {
            clock.set().await?;
            // Closed only once dmail stops.
            let _ = out.try_send(Out::ClockSet);
        }
    };
    let end: std::io::Result<()> = follow.await;
    if let Err(e) = end {
        eprintln!("dmail: following the clock: {e}");
    }
}

/// The publisher: applies the core's changes one by one.
async fn publish(conn: Connection, changes: Receiver<Out>) {
    while let Ok(out) = changes.recv().await {
        if let Err(e) = apply(&conn, out).await {
            eprintln!("dmail: publishing: {e}");
        }
    }
}

async fn apply(conn: &Connection, out: Out) -> zbus::Result<()> {
    let server = conn.object_server();
    match out {
        Out::Modem(p) => {
            let iface = server.interface::<_, Modem>(PATH).await?;
            let mut m = iface.get_mut().await;
            let old = std::mem::replace(&mut m.props, p.clone());
            let e = iface.signal_emitter();
            if old.state != p.state {
                m.state_changed(e).await?;
            }
            if old.technology != p.technology {
                m.technology_changed(e).await?;
            }
            if old.signal != p.signal {
                m.signal_changed(e).await?;
            }
            if old.operator != p.operator {
                m.operator_changed(e).await?;
            }
            if old.roaming != p.roaming {
                m.roaming_changed(e).await?;
            }
            if old.pin_retries != p.pin_retries {
                m.pin_retries_changed(e).await?;
            }
            if old.sim_slot != p.sim_slot {
                m.sim_slot_changed(e).await?;
            }
            if old.number != p.number {
                m.number_changed(e).await?;
            }
            if old.attached != p.attached {
                m.attached_changed(e).await?;
            }
            if old.ims != p.ims {
                m.ims_changed(e).await?;
            }
            if old.radio_powered != p.radio_powered {
                m.radio_powered_changed(e).await?;
            }
            if old.preferred_mode != p.preferred_mode {
                m.preferred_mode_changed(e).await?;
            }
            if old.last_reject != p.last_reject {
                m.last_reject_changed(e).await?;
            }
        }
        Out::Data(p) => {
            let iface = server.interface::<_, Data>(PATH).await?;
            let mut d = iface.get_mut().await;
            let old = std::mem::replace(&mut d.props, p.clone());
            let e = iface.signal_emitter();
            if old.enabled != p.enabled {
                d.enabled_changed(e).await?;
            }
            if old.state != p.state {
                d.state_changed(e).await?;
            }
            if old.interface != p.interface {
                d.interface_changed(e).await?;
            }
            if old.apn != p.apn {
                d.apn_changed(e).await?;
            }
            if old.address != p.address {
                d.address_changed(e).await?;
            }
            if old.dns != p.dns {
                d.dns_changed(e).await?;
            }
            if old.mtu != p.mtu {
                d.mtu_changed(e).await?;
            }
            if old.since != p.since {
                d.since_changed(e).await?;
            }
            if old.retry_at != p.retry_at {
                d.retry_at_changed(e).await?;
            }
            if old.drops != p.drops {
                d.drops_changed(e).await?;
            }
            if old.last_failure != p.last_failure {
                d.last_failure_changed(e).await?;
            }
        }
        Out::Sims(p) => {
            let iface = server.interface::<_, Sims>(PATH).await?;
            let mut s = iface.get_mut().await;
            let old = std::mem::replace(&mut s.props, p);
            let was = (old.or_main(old.call_slot), old.or_main(old.message_slot));
            let e = iface.signal_emitter();
            if (&old.main, &old.other) != (&s.props.main, &s.props.other) {
                s.sims_changed(e).await?;
            }
            if was.0 != s.call_slot() {
                s.call_slot_changed(e).await?;
            }
            if was.1 != s.message_slot() {
                s.message_slot_changed(e).await?;
            }
        }
        Out::Calls(calls, slots) => {
            let iface = server.interface::<_, Voice>(PATH).await?;
            let mut v = iface.get_mut().await;
            if v.slots != slots {
                v.slots = slots;
                v.call_slots_changed(iface.signal_emitter()).await?;
            }
            if v.calls != calls {
                v.calls = calls;
                v.calls_changed(iface.signal_emitter()).await?;
            }
        }
        Out::DeliveryReports(enabled) => {
            let iface = server.interface::<_, Messages>(PATH).await?;
            let mut m = iface.get_mut().await;
            if m.delivery_reports != enabled {
                m.delivery_reports = enabled;
                m.delivery_reports_changed(iface.signal_emitter()).await?;
            }
        }
        Out::MessageReceived(id, peer) => {
            let e = SignalEmitter::new(conn, PATH)?;
            Messages::message_received(&e, id, &peer).await?;
        }
        Out::MessageChanged(id, state) => {
            let e = SignalEmitter::new(conn, PATH)?;
            Messages::message_changed(&e, id, &state).await?;
        }
        Out::CallEnded(c) => {
            let e = SignalEmitter::new(conn, PATH)?;
            Voice::call_ended(&e, c.0, &c.1, &c.2, c.4.date()).await?;
        }
        Out::CallLogged(id) => {
            let e = SignalEmitter::new(conn, PATH)?;
            Voice::call_logged(&e, id).await?;
        }
        Out::ContactsChanged => {
            let e = SignalEmitter::new(conn, PATH)?;
            Contacts::changed(&e).await?;
        }
        Out::Location(p) => {
            let iface = server.interface::<_, Location>(PATH).await?;
            let mut l = iface.get_mut().await;
            let old = std::mem::replace(&mut l.props, p.clone());
            let e = iface.signal_emitter();
            if old.state != p.state {
                l.state_changed(e).await?;
            }
            // Accuracies first: a client that keeps them has the fix's own
            // when Position changes.
            if old.fix != p.fix {
                l.accuracies_changed(e).await?;
                l.position_changed(e).await?;
            }
            if old.satellites != p.satellites {
                l.satellites_changed(e).await?;
            }
            if old.satellites_used != p.satellites_used {
                l.satellites_used_changed(e).await?;
            }
            if old.satellites_tracked != p.satellites_tracked {
                l.satellites_tracked_changed(e).await?;
            }
        }
        Out::ClockSet => {
            let never = |when: &Moment| *when == Moment::NEVER;
            let iface = server.interface::<_, Modem>(PATH).await?;
            let m = iface.get().await;
            if !never(&m.props.last_reject.1) {
                m.last_reject_changed(iface.signal_emitter()).await?;
            }
            let iface = server.interface::<_, Sims>(PATH).await?;
            let s = iface.get().await;
            if !s.props.list().iter().all(|p| never(&p.last_reject.1)) {
                s.sims_changed(iface.signal_emitter()).await?;
            }
            let iface = server.interface::<_, Data>(PATH).await?;
            let d = iface.get().await;
            if !never(&d.props.since) {
                d.since_changed(iface.signal_emitter()).await?;
            }
            if !never(&d.props.retry_at) {
                d.retry_at_changed(iface.signal_emitter()).await?;
            }
            if !never(&d.props.last_failure.1) {
                d.last_failure_changed(iface.signal_emitter()).await?;
            }
            let iface = server.interface::<_, Voice>(PATH).await?;
            let v = iface.get().await;
            if !v.calls.iter().all(|call| never(&call.4)) {
                v.calls_changed(iface.signal_emitter()).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sims(other: Option<&str>) -> SimsProps {
        let sim = |slot, state: &str| ModemProps {
            state: state.into(),
            ..ModemProps::starting(slot)
        };
        SimsProps {
            main: sim(2, "registered"),
            other: other.map(|state| sim(1, state)),
            call_slot: 0,
            message_slot: 1,
        }
    }

    #[test]
    fn a_choice_falls_back_to_the_main_sim_only_while_it_cannot_be_used() {
        let both = sims(Some("registered"));
        assert_eq!(both.or_main(both.call_slot), 2);
        assert_eq!(both.or_main(both.message_slot), 1);
        for state in ["locked", DISABLED, "off"] {
            assert_eq!(sims(Some(state)).or_main(1), 2);
        }
        assert_eq!(sims(None).or_main(1), 2);
    }

    #[test]
    fn a_named_sim_is_never_another() {
        assert_eq!(sims(Some("searching")).named(1).unwrap(), 1);
        assert_eq!(sims(Some("locked")).named(2).unwrap(), 2);
        assert!(matches!(
            sims(Some("locked")).named(1),
            Err(Error::NotReady(_))
        ));
        assert!(matches!(sims(None).named(1), Err(Error::InvalidArgs(_))));
    }

    #[test]
    fn a_conversation_keeps_its_sim() {
        let both = sims(Some("registered"));
        assert_eq!(both.for_conversation(2), 2);
        assert_eq!(both.for_conversation(1), 1);
        assert_eq!(both.for_conversation(0), 1);
        // Its SIM is out, or off: the chosen one, which falls back too.
        assert_eq!(sims(None).for_conversation(1), 2);
        assert_eq!(sims(Some(DISABLED)).for_conversation(1), 2);
    }

    #[test]
    fn lists_sims_by_slot() {
        let both = sims(Some(DISABLED));
        let slots: Vec<u8> = both.list().iter().map(|sim| sim.sim_slot).collect();
        assert_eq!(slots, [1, 2]);
    }
}
