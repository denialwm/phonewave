//! IMS on a SIT modem: the CP runs the IMS stack (AIMS) itself; dmail gives
//! it an IMS PDN, the phone's identity and the PDN's details, then follows
//! its registration. See DESIGN.md, SIT, step 8.

use std::time::{Duration, Instant};

use super::aims::{self, Identity, RegState};
use super::msg::{self, DataCall, id};
use super::port::{Error as SitError, Port};
use crate::config::{CarrierExtras, ImsConfig};
use crate::daemon::log;

/// The IMS PDN's context id: after the attach APN's (1) and the internet
/// call's (2). On carriers whose attach PDN is the IMS PDN, the CP answers
/// a setup here with that PDN.
pub const CID: u8 = 3;
const ASK: Duration = Duration::from_secs(10);
const SETUP_WAIT: Duration = Duration::from_secs(40);
const DEACT_WAIT: Duration = Duration::from_secs(20);
/// The stack answers within about a second when it registers.
const REGISTER_WAIT: Duration = Duration::from_secs(60);
const FIRST_PAUSE: Duration = Duration::from_secs(30);
const LAST_PAUSE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not started: no SIM, not attached, or no `[ims]` in the device file.
    Off,
    /// Waiting for the stack's registration indication.
    Waiting,
    Registered,
    /// A try failed; the next one waits for `at`.
    Pause,
}

impl State {
    /// For `Modem1.Ims`.
    pub fn shown(self) -> &'static str {
        match self {
            State::Off => "off",
            State::Waiting | State::Pause => "registering",
            State::Registered => "registered",
        }
    }
}

pub struct Ims {
    config: Option<ImsConfig>,
    pub state: State,
    /// When a wait ends: the registration's, or the pause's.
    pub at: Option<Instant>,
    pause: Duration,
    /// The stack is reset before a start from off: it keeps a registration
    /// across a dmail restart and a radio cycle, and then sends no new
    /// indication (Pixel 6, 2026-12-05: after RestartRadio it stayed silent
    /// until reset, then registered in 1.2 s). A failed try resets it itself.
    reset: bool,
    pdn: Option<DataCall>,
    /// The phone's own number, from the registration's tel: URI.
    pub number: Option<String>,
}

/// Why a try failed: the port gone ends the life; anything else is logged
/// and tried again later.
enum Failed {
    Gone,
    Why(String),
}

impl From<SitError> for Failed {
    fn from(e: SitError) -> Self {
        match e {
            SitError::Gone => Failed::Gone,
            e => Failed::Why(e.to_string()),
        }
    }
}

impl Ims {
    pub fn new(config: Option<ImsConfig>) -> Self {
        Self {
            config,
            state: State::Off,
            at: None,
            pause: FIRST_PAUSE,
            reset: false,
            pdn: None,
            number: None,
        }
    }

    /// Whether `check` would start a try now, so the caller can enable PS
    /// data permission and let the CP settle before the setup goes out.
    pub fn wants_start(&self, ready: bool) -> bool {
        ready && self.state == State::Off && self.config.is_some()
    }

    /// Starts IMS when it is off and may run (`ready`: SIM ready, packet
    /// service attached). `extras`: what dmail knows about the carrier.
    pub async fn check(
        &mut self,
        port: &Port,
        ready: bool,
        extras: &CarrierExtras,
    ) -> Result<(), SitError> {
        if self.state != State::Off || !ready {
            return Ok(());
        }
        let Some(config) = &self.config else {
            return Ok(());
        };
        let identity = identity(config, extras);
        match self.start(port, extras.ims_apn(), &identity).await {
            Ok(()) => Ok(()),
            Err(Failed::Gone) => Err(SitError::Gone),
            Err(Failed::Why(e)) => self.fail(port, &e).await,
        }
    }

    async fn start(&mut self, port: &Port, apn: &str, identity: &Identity) -> Result<(), Failed> {
        if !self.reset {
            self.reset = true;
            self.teardown(port).await?;
        }
        let pdn = self.pdn(port, apn).await?;
        if pdn.pcscf4.is_empty() && pdn.pcscf6.is_empty() {
            return Err(Failed::Why(format!(
                "the IMS PDN ({apn}) came without IMS servers (P-CSCFs)"
            )));
        }
        log(format!(
            "IMS: PDN on cid {CID}, {}, {} IMS servers",
            super::data::shown_address(&pdn),
            pdn.pcscf4.len() + pdn.pcscf6.len()
        ));
        port.request(id::AIMS_STACK_START, &aims::STACK, ASK)
            .await?;
        port.request(id::SET_VOICE_OPERATION, &aims::VOICE_OPERATION, ASK)
            .await?;
        port.request(
            id::AIMS_HIDDEN_MENU,
            &aims::hidden_menu_identity(identity),
            ASK,
        )
        .await?;
        port.request(id::AIMS_HIDDEN_MENU, &aims::hidden_menu_media(), ASK)
            .await?;
        port.request(id::AIMS_ADD_PDN_INFO, &aims::add_pdn_info(&pdn), ASK * 2)
            .await?;
        self.pdn = Some(pdn);
        // The indication may have come already, while ADD_PDN_INFO waited.
        if self.state != State::Registered {
            self.state = State::Waiting;
            self.at = Some(Instant::now() + REGISTER_WAIT);
        }
        Ok(())
    }

    /// The IMS PDN: the CP's, if it lists one up already (dmail restarted),
    /// else a setup; a refused one deactivates the cid once and tries again,
    /// as for data. Never deactivated otherwise: on Verizon's network it is
    /// the attach PDN, and that would detach.
    async fn pdn(&self, port: &Port, apn: &str) -> Result<DataCall, Failed> {
        let list = port.request(id::GET_DATA_CALL_LIST, &[], ASK).await?;
        if let Some(call) = msg::find_data_call(&list, CID).filter(|c| c.active) {
            log(format!("IMS: adopting the PDN on cid {CID}"));
            return Ok(call);
        }
        log(format!(
            "IMS: asking for the IMS PDN on cid {CID}, APN {apn:?}"
        ));
        let setup = msg::setup_ims_call(CID, apn, msg::PDP_IPV4V6);
        let call = |p: Vec<u8>| msg::data_call(&p).unwrap_or_default();
        let first = call(
            port.request(id::SETUP_DATA_CALL, &setup, SETUP_WAIT)
                .await?,
        );
        if first.active {
            return Ok(first);
        }
        log(format!(
            "IMS: PDN refused (cause {:#x}); deactivating cid {CID} and trying again",
            first.fail_cause
        ));
        // Refused: there is no call on the cid to lose.
        let _ = port
            .request(id::DEACT_DATA_CALL, &msg::deact_data_call(CID), DEACT_WAIT)
            .await;
        let again = call(
            port.request(id::SETUP_DATA_CALL, &setup, SETUP_WAIT)
                .await?,
        );
        if again.active {
            Ok(again)
        } else {
            Err(Failed::Why(format!(
                "the IMS PDN was refused (cause {:#x})",
                again.fail_cause
            )))
        }
    }

    /// Resets the stack: the PDN taken from it, the stack stopped. Either
    /// may be refused when there is nothing to undo.
    async fn teardown(&self, port: &Port) -> Result<(), Failed> {
        for (what, msg_id, payload) in [
            (
                "removing the PDN",
                id::AIMS_DEL_PDN_INFO,
                &aims::DEL_PDN[..],
            ),
            ("stopping the stack", id::AIMS_STACK_STOP, &aims::STACK[..]),
        ] {
            match port.request(msg_id, payload, ASK).await {
                Ok(_) => {}
                Err(SitError::Gone) => return Err(Failed::Gone),
                Err(e) => log(format!("IMS: {what}: {e}")),
            }
        }
        Ok(())
    }

    /// A try failed: reset the stack, pause, double the next pause.
    async fn fail(&mut self, port: &Port, why: &str) -> Result<(), SitError> {
        log(format!(
            "IMS: {why}; trying again in {} s",
            self.pause.as_secs()
        ));
        self.state = State::Pause;
        self.at = Some(Instant::now() + self.pause);
        self.pause = (self.pause * 2).min(LAST_PAUSE);
        self.pdn = None;
        match self.teardown(port).await {
            Err(Failed::Gone) => Err(SitError::Gone),
            _ => Ok(()),
        }
    }

    /// IND_AIMS_REGISTRATION.
    pub async fn on_registration(&mut self, port: &Port, p: &[u8]) -> Result<(), SitError> {
        let Some(r) = aims::registration(p) else {
            return Ok(());
        };
        match r.state {
            RegState::Registered | RegState::Limited => {
                if self.state != State::Registered {
                    let limited = if r.state == RegState::Limited {
                        " (limited)"
                    } else {
                        ""
                    };
                    // The URIs hold the phone's number: not logged.
                    log(format!("IMS: registered{limited}, feature {}", r.feature));
                }
                if let Some(n) = r.uris.as_deref().and_then(tel_number) {
                    self.number = Some(n);
                }
                self.state = State::Registered;
                self.at = None;
                self.pause = FIRST_PAUSE;
                Ok(())
            }
            RegState::NotRegistered => match self.state {
                State::Registered => {
                    self.fail(port, &format!("registration lost (status {})", r.status))
                        .await
                }
                State::Waiting if r.status != 0 => {
                    self.fail(port, &format!("registration failed (status {})", r.status))
                        .await
                }
                _ => Ok(()),
            },
            RegState::Other(n) => {
                log(format!("IMS: registration state {n}, status {}", r.status));
                Ok(())
            }
        }
    }

    /// IND_DATA_CALL_LIST_CHANGED. The list is asked again: the one an
    /// indication carries can be older than the IMS PDN's setup (Pixel 6,
    /// 2026-12-05: right after the setup it lacked cid 3). A record's active
    /// flag moves between 1 and 2 (dormant, up) all the time: only a PDN gone
    /// or inactive counts. New addresses or servers go to the stack.
    pub async fn on_calls(&mut self, port: &Port) -> Result<(), SitError> {
        if !matches!(self.state, State::Waiting | State::Registered) {
            return Ok(());
        }
        let list = match port.request(id::GET_DATA_CALL_LIST, &[], ASK).await {
            Ok(list) => list,
            Err(SitError::Gone) => return Err(SitError::Gone),
            Err(e) => {
                log(format!("IMS: data calls: {e}"));
                return Ok(());
            }
        };
        match msg::find_data_call(&list, CID).filter(|c| c.active) {
            None => self.fail(port, "the IMS PDN went down").await,
            Some(call) => {
                let moved = self.pdn.as_ref().is_some_and(|old| {
                    (old.ipv4, old.ipv6, &old.pcscf4, &old.pcscf6)
                        != (call.ipv4, call.ipv6, &call.pcscf4, &call.pcscf6)
                });
                if moved && (!call.pcscf4.is_empty() || !call.pcscf6.is_empty()) {
                    log("IMS: the PDN's addresses changed; telling the stack");
                    match port
                        .request(id::AIMS_ADD_PDN_INFO, &aims::add_pdn_info(&call), ASK * 2)
                        .await
                    {
                        Err(SitError::Gone) => return Err(SitError::Gone),
                        Err(e) => log(format!("IMS: PDN update: {e}")),
                        Ok(_) => {}
                    }
                    self.pdn = Some(call);
                }
                Ok(())
            }
        }
    }

    /// `at` came: the registration wait ran out, or the pause is over.
    pub async fn on_timer(&mut self, port: &Port) -> Result<(), SitError> {
        self.at = None;
        match self.state {
            State::Waiting => {
                let why = format!("not registered in {} s", REGISTER_WAIT.as_secs());
                self.fail(port, &why).await
            }
            State::Pause => {
                self.state = State::Off;
                Ok(())
            }
            State::Off | State::Registered => Ok(()),
        }
    }

    /// The radio went off or the SIM away: the stack deregisters by itself.
    pub fn stopped(&mut self) {
        if self.state != State::Off {
            log("IMS: off");
        }
        self.state = State::Off;
        self.at = None;
        self.pdn = None;
        self.reset = false;
    }
}

/// The phone as stock names it, with the carrier's user agent.
fn identity(config: &ImsConfig, extras: &CarrierExtras) -> Identity {
    let mut id = Identity {
        manufacturer: config.manufacturer.clone(),
        model: config.model.clone(),
        build: config.build.clone(),
        device: config.device.clone(),
        release: config.release.clone(),
        user_agent: String::new(),
    };
    let template = extras
        .ims_user_agent
        .as_deref()
        .unwrap_or(aims::DEFAULT_USER_AGENT);
    id.user_agent = aims::user_agent(template, &id);
    id
}

/// The number in a registration's URI list's tel: URI, such as
/// `<sip:...>,<tel:+15550001111>`.
fn tel_number(uris: &str) -> Option<String> {
    uris.split(',')
        .map(|u| u.trim().trim_start_matches('<').trim_end_matches('>'))
        .find_map(|u| u.strip_prefix("tel:"))
        .map(|n| n.split(';').next().unwrap_or(n).to_owned())
        .filter(|n| n.chars().any(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ImsConfig {
        ImsConfig {
            manufacturer: "Google".into(),
            model: "Pixel 6".into(),
            build: "CP1A.260405.005".into(),
            release: "16".into(),
            sdk: "36".into(),
            device: "oriole".into(),
        }
    }

    #[test]
    fn identities() {
        let id = identity(&config(), &CarrierExtras::default());
        assert_eq!(id.user_agent, "Google Pixel 6 CP1A.260405.005");
        assert_eq!(id.device, "oriole");
        let vzw = CarrierExtras {
            ims_user_agent: Some("#MANUFACTURE#---#MODEL#---#BUILD#".into()),
            ..Default::default()
        };
        assert_eq!(
            identity(&config(), &vzw).user_agent,
            "Google---Pixel 6---CP1A.260405.005"
        );
    }

    #[test]
    fn shown_states() {
        assert_eq!(State::Pause.shown(), "registering");
        assert_eq!(State::Registered.shown(), "registered");
        assert_eq!(Ims::new(None).state.shown(), "off");
    }

    #[test]
    fn finds_the_own_number() {
        assert_eq!(
            tel_number("<sip:+15550001111@ims.example>,<tel:+15550001111;x=y>").as_deref(),
            Some("+15550001111")
        );
        assert_eq!(tel_number("<sip:a@b>"), None);
    }
}
