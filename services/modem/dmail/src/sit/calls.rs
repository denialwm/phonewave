//! Calls on a Shannon modem over IMS: the CP's IMS stack (AIMS) places and
//! takes them, and reports each call's state; dmail follows it as on QMI.
//!
//! The layouts are the stock ShannonIms app's, as the ModemManager Shannon
//! plugin (Nura) found and used them; little endian:
//!
//! - AIMS_DIAL (679 bytes): u16 call type 1 (voice), u8 CLIR 0, u16 number
//!   length, number (at most 513), the rest zero.
//! - AIMS_ANSWER: u16 call type 1, u16 media direction 1 (audio both ways),
//!   u16 video port 0.
//! - AIMS_HANGUP: u8 call id, u8 call type 1, u8 reason (0 normal, 2 reject).
//! - AIMS_SEND_DTMF: u8 call id, u8 0 (one tone of the default length), the
//!   digit as a character.
//! - AIMS_CALL_MANAGE: u8 action (1 hold, 2 resume, 6 merge), u8 call id.
//!   The outcome comes later as IND_AIMS_CALL_MANAGE: u8 result (0 done),
//!   u8 call id, u8 error, u8 action, then u16 media direction and u8 focus
//!   when there is room; the call's status follows.
//! - IND_AIMS_CALL_RING: u16 call type, u8 call id, u16 number length,
//!   number, more.
//! - IND_AIMS_CALL_STATUS: u16 call type, u8 call id, u8 state, u8
//!   multiparty, u8 users, per user if multiparty (u8, u8, u16 length, URI),
//!   u8 state reason, u8 end cause, u8 emergency, u16 length + SDP, u16 media
//!   direction, u16 length + connected party, u16 remote media, u8 ECBM, u16
//!   length + called number, more. States: 0 active, 1 holding, 2 dialing,
//!   3 alerting, 4 incoming, 5 waiting, 6 released, 7 and 8 held.
//!
//! The CP's ids start at 0; on the bus a call is its CP id + 1, as QMI's
//! start at 1.
//!
//! The CP's half of call audio: SET_AUDIO_CLK u8 1, SET_AUDIOPATH u32 1
//! (handset), SET_MUTE u32 0 while a call is set up or connected, as the
//! stock audio HAL sends them; SET_AUDIO_CLK u8 0 after the last call. On
//! Nura the uplink stayed silent until they were sent.

use crate::voice::{Call, State};

const DIAL_LEN: usize = 679;
const NUMBER_MAX: usize = 513;
const VOICE: u16 = 1;
const HANGUP_NORMAL: u8 = 0;
const HANGUP_REJECT: u8 = 2;
const MANAGE_HOLD: u8 = 1;
const MANAGE_RESUME: u8 = 2;

pub const AUDIO_CLK_ON: [u8; 1] = [1];
pub const AUDIO_CLK_OFF: [u8; 1] = [0];
pub const AUDIO_PATH_HANDSET: [u8; 4] = [1, 0, 0, 0];
pub const UNMUTE: [u8; 4] = [0; 4];

/// The bus id of a CP call id, and back.
pub fn bus_id(cp: u8) -> u8 {
    cp.wrapping_add(1)
}

pub fn cp_id(bus: u8) -> Option<u8> {
    bus.checked_sub(1)
}

/// A number dmail will dial: digits, `+` first, `*` and `#`.
pub fn dial(number: &str) -> Option<Vec<u8>> {
    let digits = number.strip_prefix('+').unwrap_or(number);
    if number.is_empty()
        || number.len() > NUMBER_MAX
        || !digits
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'*' || b == b'#')
    {
        return None;
    }
    let mut p = Vec::with_capacity(DIAL_LEN);
    p.extend_from_slice(&VOICE.to_le_bytes());
    p.push(0);
    p.extend_from_slice(&(number.len() as u16).to_le_bytes());
    p.extend_from_slice(number.as_bytes());
    p.resize(DIAL_LEN, 0);
    Some(p)
}

pub fn answer() -> [u8; 6] {
    [1, 0, 1, 0, 0, 0]
}

/// Ends a call; `reject` turns down one that rings.
pub fn hangup(cp: u8, reject: bool) -> [u8; 3] {
    let reason = if reject { HANGUP_REJECT } else { HANGUP_NORMAL };
    [cp, VOICE as u8, reason]
}

pub fn dtmf(cp: u8, digit: u8) -> [u8; 3] {
    [cp, 0, digit]
}

/// Puts a call on hold (`hold`), or takes it off.
pub fn manage_hold(cp: u8, hold: bool) -> [u8; 2] {
    [if hold { MANAGE_HOLD } else { MANAGE_RESUME }, cp]
}

/// A hold or resume the CP turned down: the call's bus id, the action
/// (`true` hold) and the CP's error; None when it was done.
pub fn manage_failed(p: &[u8]) -> Option<(u8, bool, u8)> {
    match *p {
        [result, cp, error, action, ..] if result != 0 => {
            Some((bus_id(cp), action == MANAGE_HOLD, error))
        }
        _ => None,
    }
}

/// The number in a SIP or tel URI: `<sip:+1555@host;user=phone>` is
/// `+1555`.
fn number(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let s = s.trim().trim_start_matches('<');
    let s = ["sip:", "tel:", "SIP:", "TEL:"]
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .unwrap_or(s);
    s.split(['@', ';', '>']).next().unwrap_or("").to_string()
}

struct Reader<'a> {
    p: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.p.get(self.at..self.at + n)?;
        self.at += n;
        Some(b)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    /// A u16 length, then that many bytes.
    fn field(&mut self) -> Option<&'a [u8]> {
        let n = self.u16()? as usize;
        self.bytes(n)
    }
}

/// A ringing call: its CP id and the caller's number (empty if withheld).
pub fn ring(p: &[u8]) -> Option<(u8, String)> {
    let mut r = Reader { p, at: 0 };
    r.u16()?;
    let id = r.u8()?;
    // A number cut short by the payload's end is taken as far as it goes.
    let n = r.u16()? as usize;
    let raw = p.get(r.at..(r.at + n).min(p.len())).unwrap_or(&[]);
    Some((id, number(raw)))
}

/// A call status: the call as the bus shows it, and the end cause.
#[derive(Debug, PartialEq, Eq)]
pub struct Status {
    pub cp: u8,
    pub state: State,
    /// The other side: the connected party, or for a call placed here the
    /// number called. Empty when not given.
    pub connected: String,
    pub called: String,
    pub end_cause: u8,
}

pub fn status(p: &[u8]) -> Option<Status> {
    let mut r = Reader { p, at: 0 };
    r.u16()?;
    let cp = r.u8()?;
    let state = match r.u8()? {
        0 => State::Active,
        1 | 7 | 8 => State::Held,
        2 => State::Dialing,
        3 => State::Alerting,
        4 => State::Incoming,
        5 => State::Waiting,
        6 => State::Ended,
        _ => return None,
    };
    let multiparty = r.u8()?;
    let users = r.u8()?;
    let mut rest = || -> Option<(String, String, u8)> {
        if multiparty != 0 {
            for _ in 0..users {
                r.u8()?;
                r.u8()?;
                r.field()?;
            }
        }
        r.u8()?;
        let end_cause = r.u8()?;
        r.u8()?;
        r.field()?;
        r.u16()?;
        let connected = number(r.field()?);
        r.u16()?;
        r.u8()?;
        let called = number(r.field()?);
        Some((connected, called, end_cause))
    };
    // The numbers are a help, not a need: a short status still moves the
    // call along.
    let (connected, called, end_cause) = rest().unwrap_or_default();
    Some(Status {
        cp,
        state,
        connected,
        called,
        end_cause,
    })
}

/// The calls as the CP reported them last, in the form dmail's call
/// tracking takes.
#[derive(Default)]
pub struct Calls {
    pub list: Vec<Call>,
}

impl Calls {
    /// A call rings: it is new, or an update of one already known.
    pub fn on_ring(&mut self, cp: u8, number: String) {
        let id = bus_id(cp);
        match self.list.iter_mut().find(|c| c.id == id) {
            Some(c) => {
                c.state = State::Incoming;
                if c.number.is_empty() {
                    c.number = number;
                }
            }
            None => self.list.push(Call {
                id,
                state: State::Incoming,
                incoming: true,
                number,
                inband_audio: None,
            }),
        }
    }

    /// Takes a status. Returns true when it shows a call placed here that
    /// was not known: the answer to a Dial.
    pub fn on_status(&mut self, s: Status) -> bool {
        let id = bus_id(s.cp);
        if let Some(c) = self.list.iter_mut().find(|c| c.id == id) {
            c.state = s.state;
            if c.number.is_empty() {
                c.number = if c.incoming {
                    s.connected
                } else {
                    s.called.or(s.connected)
                };
            }
            return false;
        }
        if s.state == State::Ended {
            return false;
        }
        let incoming = matches!(s.state, State::Incoming | State::Waiting);
        let number = if incoming {
            s.connected
        } else {
            s.called.or(s.connected)
        };
        self.list.push(Call {
            id,
            state: s.state,
            incoming,
            number,
            inband_audio: None,
        });
        !incoming
    }

    /// What goes to the tracking: every call, ended ones once.
    pub fn take(&mut self) -> Vec<Call> {
        let listed = self.list.clone();
        self.list.retain(|c| c.state != State::Ended);
        listed
    }

    /// Ends every call: IMS or the radio went.
    pub fn end_all(&mut self) {
        for c in &mut self.list {
            c.state = State::Ended;
        }
    }

    /// Calls the CP needs its audio for: set up or connected.
    pub fn need_audio(&self) -> bool {
        self.list.iter().any(|c| {
            matches!(
                c.state,
                State::Dialing | State::Alerting | State::Active | State::Held
            )
        })
    }

    /// The call's state, if it is known.
    pub fn state(&self, id: u8) -> Option<State> {
        self.list.iter().find(|c| c.id == id).map(|c| c.state)
    }

    /// A call that rings, the way Hangup turns it down.
    pub fn ringing(&self, id: u8) -> bool {
        self.list
            .iter()
            .any(|c| c.id == id && matches!(c.state, State::Incoming | State::Waiting))
    }

    pub fn has(&self, id: u8) -> bool {
        self.list.iter().any(|c| c.id == id)
    }
}

trait OrEmpty {
    fn or(self, other: String) -> String;
}

impl OrEmpty for String {
    fn or(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(s: &str) -> Vec<u8> {
        let mut v = (s.len() as u16).to_le_bytes().to_vec();
        v.extend_from_slice(s.as_bytes());
        v
    }

    /// A status as the CP sends it, up to the called number.
    fn status_ind(cp: u8, state: u8, connected: &str, called: &str) -> Vec<u8> {
        let mut p = vec![1, 0, cp, state, 0, 1];
        p.extend_from_slice(&[0, 16, 0]); // reason, end cause, emergency
        p.extend(field("v=0"));
        p.extend_from_slice(&[1, 0]);
        p.extend(field(connected));
        p.extend_from_slice(&[0, 0, 0]);
        p.extend(field(called));
        p.extend_from_slice(&[0; 7]);
        p
    }

    #[test]
    fn requests() {
        let p = dial("+12565550100").unwrap();
        assert_eq!(p.len(), DIAL_LEN);
        assert_eq!(&p[..5], &[1, 0, 0, 12, 0]);
        assert_eq!(&p[5..17], b"+12565550100");
        assert!(p[17..].iter().all(|&b| b == 0));
        assert!(dial("*611#").is_some());
        assert!(dial("").is_none());
        assert!(dial("12a").is_none());
        assert!(dial("1+2").is_none());
        assert_eq!(answer(), [1, 0, 1, 0, 0, 0]);
        assert_eq!(hangup(0, false), [0, 1, 0]);
        assert_eq!(hangup(1, true), [1, 1, 2]);
        assert_eq!(manage_hold(0, true), [1, 0]);
        assert_eq!(manage_hold(2, false), [2, 2]);
        assert_eq!(manage_failed(&[0, 0, 0, 1, 1, 0, 1]), None);
        assert_eq!(manage_failed(&[1, 0, 9, 2]), Some((1, false, 9)));
        assert_eq!(dtmf(0, b'5'), [0, 0, b'5']);
        assert_eq!((bus_id(0), cp_id(1), cp_id(0)), (1, Some(0), None));
    }

    #[test]
    fn numbers() {
        assert_eq!(
            number(b"<sip:+12565550100@vzims.com;user=phone>"),
            "+12565550100"
        );
        assert_eq!(number(b"tel:+12565550100"), "+12565550100");
        assert_eq!(number(b"2565550100"), "2565550100");
        assert_eq!(number(b""), "");
    }

    #[test]
    fn rings() {
        let mut p = vec![1, 0, 2];
        p.extend(field("tel:+12565550100"));
        p.extend_from_slice(&[0, 0]);
        assert_eq!(ring(&p), Some((2, "+12565550100".into())));
        assert_eq!(ring(&[1, 0]), None);
    }

    #[test]
    fn statuses() {
        let s = status(&status_ind(0, 3, "", "<tel:+12565550100>")).unwrap();
        assert_eq!(s.cp, 0);
        assert_eq!(s.state, State::Alerting);
        assert_eq!(s.called, "+12565550100");
        assert_eq!(s.end_cause, 16);
        // Cut short after the state: still a status.
        let s = status(&[1, 0, 0, 6, 0, 0]).unwrap();
        assert_eq!(s.state, State::Ended);
        assert_eq!(status(&[1, 0, 0, 9, 0, 0]), None);
    }

    #[test]
    fn outgoing_call() {
        let mut calls = Calls::default();
        let new = calls.on_status(status(&status_ind(0, 2, "", "+12565550100")).unwrap());
        assert!(new);
        assert!(calls.need_audio());
        assert_eq!(calls.list[0].id, 1);
        assert_eq!(calls.list[0].number, "+12565550100");
        assert!(!calls.on_status(status(&status_ind(0, 0, "+12565550100", "")).unwrap()));
        assert_eq!(calls.take()[0].state, State::Active);
        calls.on_status(status(&status_ind(0, 6, "", "")).unwrap());
        assert_eq!(calls.take()[0].state, State::Ended);
        assert!(calls.list.is_empty());
        assert!(!calls.need_audio());
    }

    #[test]
    fn incoming_call() {
        let mut calls = Calls::default();
        calls.on_ring(0, "+12565550100".into());
        assert!(calls.ringing(1));
        assert!(!calls.need_audio());
        // The status that follows the ring is no answer to a Dial.
        assert!(!calls.on_status(status(&status_ind(0, 4, "+12565550100", "")).unwrap()));
        calls.on_status(status(&status_ind(0, 0, "", "")).unwrap());
        assert!(!calls.ringing(1));
        assert!(calls.list[0].incoming);
        calls.end_all();
        assert_eq!(calls.take()[0].state, State::Ended);
        assert!(calls.list.is_empty());
    }
}
