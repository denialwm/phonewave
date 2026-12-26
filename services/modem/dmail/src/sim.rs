//! The SIM (UIM): card status, the provisioning session, PIN1.

use std::rc::Rc;
use std::time::Duration;

use crate::phonebook::{self, File, Records};
use crate::qmi::{Client, Error, Message};

const READ_TRANSPARENT: u16 = 0x20;
const READ_RECORD: u16 = 0x21;
const WRITE_RECORD: u16 = 0x23;
const GET_FILE_ATTRIBUTES: u16 = 0x24;
const VERIFY_PIN: u16 = 0x26;
const REGISTER_EVENTS: u16 = 0x2e;
const GET_CARD_STATUS: u16 = 0x2f;
pub const CARD_STATUS_IND: u16 = 0x32;
const EVENT_CARD_STATUS: u32 = 1 << 0;
const CHANGE_PROVISIONING_SESSION: u16 = 0x38;
/// The GSM/UMTS provisioning sessions: the primary one is subscription 1,
/// the one NAS and WMS clients use unless bound to another. WDS clients
/// must name it on a modem with two SIMs (`data::bind_subscription`).
pub const SESSION_PRIMARY_GW: u8 = 0;
pub const SESSION_SECONDARY_GW: u8 = 2;
const PIN1: u8 = 1;
/// EF_SPN, under the USIM's ADF: MF 3F00, ADF 7FFF (TS 31.102 4.2.12).
const EF_SPN: u16 = 0x6f46;
const ADF_USIM_PATH: [u8; 4] = [0x00, 0x3f, 0xff, 0x7f];
/// The QMI error for a request that changes nothing, such as activating an
/// active session.
const NO_EFFECT: u16 = 0x1a;
const SIM_FILE_NOT_FOUND: u16 = 0x50;
/// A file whose records all have one length, in a fixed order.
const LINEAR_FIXED: u8 = 2;
const TIMEOUT: Duration = Duration::from_secs(10);

pub const CARD_PRESENT: u8 = 1;
pub const APP_USIM: u8 = 2;
pub const APP_READY: u8 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    NotInitialized,
    Required,
    Verified,
    Disabled,
    Blocked,
    PermanentlyBlocked,
    Unknown(u8),
}

impl From<u8> for Pin {
    fn from(state: u8) -> Self {
        match state {
            0 => Pin::NotInitialized,
            1 => Pin::Required,
            2 => Pin::Verified,
            3 => Pin::Disabled,
            4 => Pin::Blocked,
            5 => Pin::PermanentlyBlocked,
            other => Pin::Unknown(other),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub kind: u8,
    pub state: u8,
    /// Personalization (SIM lock): its state and the feature it checks.
    pub perso_state: u8,
    pub perso_feature: u8,
    pub aid: Vec<u8>,
    pub pin1: Pin,
    pub pin1_retries: u8,
    pub puk1_retries: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub state: u8,
    pub error: u8,
    pub apps: Vec<App>,
}

impl Card {
    pub fn usim(&self) -> Option<&App> {
        self.apps.iter().find(|a| a.kind == APP_USIM)
    }
}

/// The cards, one per slot, and the slots the GSM/UMTS provisioning sessions
/// run on (1-based), if they run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub cards: Vec<Card>,
    pub primary: Option<u8>,
    pub secondary: Option<u8>,
}

/// The Card Status TLV of Get Card Status.
pub fn parse_card_status(v: &[u8]) -> Result<Status, Error> {
    let bad = Error::Malformed("card status");
    let byte = |i: usize| v.get(i).copied().ok_or(Error::Malformed("card status"));
    // A session's app: the slot index in the high byte, the app's in the low
    // one; 0xffff for none.
    let session_slot = |i: usize| match (byte(i), byte(i + 1)) {
        (Ok(0xff), Ok(0xff)) => Ok(None),
        (Ok(_), Ok(slot)) => Ok(Some(slot + 1)),
        (Err(e), _) | (_, Err(e)) => Err(e),
    };
    let (primary, secondary) = (session_slot(0)?, session_slot(4)?);
    let count = byte(8)?;
    let mut pos = 9;
    let mut cards = Vec::new();
    for _ in 0..count {
        let (state, error, app_count) = (byte(pos)?, byte(pos + 4)?, byte(pos + 5)?);
        pos += 6;
        let mut apps = Vec::new();
        for _ in 0..app_count {
            let aid_len = byte(pos + 6)? as usize;
            let app = v
                .get(pos..pos + 14 + aid_len)
                .ok_or(Error::Malformed("card status"))?;
            let pin = 7 + aid_len;
            apps.push(App {
                kind: app[0],
                state: app[1],
                perso_state: app[2],
                perso_feature: app[3],
                aid: app[7..pin].to_vec(),
                pin1: Pin::from(app[pin + 1]),
                pin1_retries: app[pin + 2],
                puk1_retries: app[pin + 3],
            });
            pos += 14 + aid_len;
        }
        cards.push(Card { state, error, apps });
    }
    if pos > v.len() {
        return Err(bad);
    }
    Ok(Status {
        cards,
        primary,
        secondary,
    })
}

pub async fn card_status(uim: &Client) -> Result<Status, Error> {
    let reply = uim.call(Message::request(GET_CARD_STATUS), TIMEOUT).await?;
    parse_card_status(reply.tlv(0x10).ok_or(Error::Malformed("no card status"))?)
}

/// Asks for a Card Status indication whenever a card, an app or a PIN changes
/// state.
pub async fn report_status(uim: &Client) -> Result<(), Error> {
    let msg = Message::request(REGISTER_EVENTS).with(0x01, EVENT_CARD_STATUS.to_le_bytes());
    uim.call(msg, TIMEOUT).await.map(drop)
}

/// The cards and sessions in a Card Status indication.
pub fn parse_status_indication(msg: &Message) -> Result<Status, Error> {
    parse_card_status(msg.tlv(0x10).ok_or(Error::Malformed("no card status"))?)
}

/// Activates the primary provisioning session on `slot` (1-based) with
/// `aid`. An already active session counts as success.
pub async fn activate(uim: &Client, slot: u8, aid: &[u8]) -> Result<(), Error> {
    let mut info = vec![slot, aid.len() as u8];
    info.extend_from_slice(aid);
    let msg = Message::request(CHANGE_PROVISIONING_SESSION)
        .with(0x01, [SESSION_PRIMARY_GW, 1])
        .with(0x10, info);
    match uim.call(msg, TIMEOUT).await {
        Err(Error::Qmi(NO_EFFECT)) => Ok(()),
        other => other.map(drop),
    }
}

/// Ends a provisioning session, whichever app it runs on. An inactive
/// session counts as success.
pub async fn deactivate(uim: &Client, session: u8) -> Result<(), Error> {
    let msg = Message::request(CHANGE_PROVISIONING_SESSION).with(0x01, [session, 0]);
    match uim.call(msg, TIMEOUT).await {
        Err(Error::Qmi(NO_EFFECT)) => Ok(()),
        other => other.map(drop),
    }
}

/// The provider name in EF_SPN: a display condition byte, then the name.
pub fn parse_spn(file: &[u8]) -> Option<String> {
    let name = phonebook::decode_alpha(file.get(1..)?);
    (!name.is_empty()).then_some(name)
}

/// The provider name the SIM holds, if it holds one.
pub async fn service_provider_name(uim: &Client) -> Result<Option<String>, Error> {
    let mut file = EF_SPN.to_le_bytes().to_vec();
    file.push(ADF_USIM_PATH.len() as u8);
    file.extend_from_slice(&ADF_USIM_PATH);
    let msg = Message::request(READ_TRANSPARENT)
        .with(0x01, [SESSION_PRIMARY_GW, 0])
        .with(0x02, file)
        // Offset 0, length 0: the whole file.
        .with(0x03, [0, 0, 0, 0]);
    let reply = uim.call(msg, TIMEOUT).await?;
    // The read result: a length, then the file's bytes.
    Ok(match reply.tlv(0x11) {
        Some([a, b, rest @ ..]) => rest
            .get(..u16::from_le_bytes([*a, *b]) as usize)
            .and_then(parse_spn),
        _ => None,
    })
}

/// The open SIM's files, on the primary session.
pub struct SimFiles(pub Rc<Client>);

impl SimFiles {
    /// A request about `file`: the session, then the file by its path from
    /// the MF.
    fn about(request: u16, file: File) -> Message {
        let mut name = file.id.to_le_bytes().to_vec();
        name.push(2 + 2 * file.path.len() as u8);
        name.extend(0x3f00u16.to_le_bytes());
        name.extend(file.path.iter().flat_map(|dir| dir.to_le_bytes()));
        Message::request(request)
            .with(0x01, [SESSION_PRIMARY_GW, 0])
            .with(0x02, name)
    }

    /// The reply, or why there is none: with the card's own status words
    /// when it refused.
    async fn call(&self, msg: Message) -> Result<Message, String> {
        let reply = self.0.request(msg, TIMEOUT).await;
        let reply = reply.map_err(|e| e.to_string())?;
        match (reply.result(), reply.tlv(0x10)) {
            (Ok(()), _) => Ok(reply),
            (Err(e), Some(&[sw1, sw2])) => Err(format!("{e}, card status {sw1:02X}{sw2:02X}")),
            (Err(e), _) => Err(e.to_string()),
        }
    }
}

/// The File Attributes TLV: size, id, type, record size, record count.
fn parse_file_attributes(v: &[u8]) -> Option<Records> {
    let &[_, _, _, _, LINEAR_FIXED, s0, s1, c0, c1, ..] = v else {
        return None;
    };
    let size = u8::try_from(u16::from_le_bytes([s0, s1])).ok()?;
    let count = u8::try_from(u16::from_le_bytes([c0, c1])).ok()?;
    (size > 0).then_some(Records { size, count })
}

impl phonebook::Card for SimFiles {
    async fn records(&self, file: File) -> Result<Option<Records>, String> {
        let reply = self
            .0
            .request(Self::about(GET_FILE_ATTRIBUTES, file), TIMEOUT)
            .await
            .map_err(|e| format!("{file}: {e}"))?;
        // 6A82 and 9404: file not found, on a UICC and on a 2G card.
        let missing = matches!(reply.tlv(0x10), Some([0x6a, 0x82] | [0x94, 0x04]));
        match reply.result() {
            Ok(()) => Ok(reply.tlv(0x11).and_then(parse_file_attributes)),
            Err(Error::Qmi(SIM_FILE_NOT_FOUND)) => Ok(None),
            Err(_) if missing => Ok(None),
            Err(e) => Err(format!("{file}: {e}")),
        }
    }

    async fn read(&self, file: File, record: u8, size: u8) -> Result<Vec<u8>, String> {
        let msg = Self::about(READ_RECORD, file).with(0x03, [record, 0, size, 0]);
        let failed = |e| format!("reading {file} record {record}: {e}");
        let reply = self.call(msg).await.map_err(failed)?;
        match reply.tlv(0x11) {
            Some([a, b, data @ ..])
                if data.len() == usize::from(size)
                    && u16::from_le_bytes([*a, *b]) == u16::from(size) =>
            {
                Ok(data.to_vec())
            }
            _ => Err(failed("no record in the answer".into())),
        }
    }

    async fn write(&self, file: File, record: u8, data: &[u8]) -> Result<(), String> {
        let mut value = vec![record, 0];
        value.extend((data.len() as u16).to_le_bytes());
        value.extend(data);
        let msg = Self::about(WRITE_RECORD, file).with(0x03, value);
        self.call(msg)
            .await
            .map(drop)
            .map_err(|e| format!("writing {file} record {record}: {e}"))
    }
}

/// Verifies PIN1 once. Returns the outcome and the retries left, which the
/// modem reports on failure too.
pub async fn verify_pin1(
    uim: &Client,
    pin: &[u8],
) -> Result<(Result<(), Error>, Option<(u8, u8)>), Error> {
    let mut info = vec![PIN1, pin.len() as u8];
    info.extend_from_slice(pin);
    let msg = Message::request(VERIFY_PIN)
        .with(0x01, [SESSION_PRIMARY_GW, 0])
        .with(0x02, info);
    let reply = uim.request(msg, TIMEOUT).await?;
    let retries = match reply.tlv(0x10) {
        Some(&[verify, unblock]) => Some((verify, unblock)),
        _ => None,
    };
    Ok((reply.result(), retries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_card_with_a_usim() {
        // The primary session on slot 1's first app, no secondary one.
        let mut v = vec![0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1];
        v.extend_from_slice(&[CARD_PRESENT, 0, 3, 10, 0, 1]);
        v.extend_from_slice(&[APP_USIM, 2, 0, 0, 0, 0, 3, 0xa0, 0x00, 0x87]);
        v.extend_from_slice(&[0, 1, 3, 10, 0, 3, 10]);
        let status = parse_card_status(&v).unwrap();
        assert_eq!((status.primary, status.secondary), (Some(1), None));
        assert_eq!(status.cards.len(), 1);
        let usim = status.cards[0].usim().unwrap();
        assert_eq!(usim.aid, [0xa0, 0x00, 0x87]);
        assert_eq!(
            (usim.pin1, usim.pin1_retries, usim.puk1_retries),
            (Pin::Required, 3, 10)
        );
    }

    #[test]
    fn rejects_truncated_status() {
        let v = [
            0,
            1,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            0xff,
            1,
            CARD_PRESENT,
            0,
            3,
            10,
            0,
            1,
            APP_USIM,
        ];
        assert!(parse_card_status(&v).is_err());
    }

    #[test]
    fn reads_the_provider_name() {
        let mut gsm = vec![0x01];
        gsm.extend_from_slice(b"Public Mobile");
        gsm.extend_from_slice(&[0xff; 3]);
        assert_eq!(parse_spn(&gsm).as_deref(), Some("Public Mobile"));
        let ucs2 = [0x00, 0x80, 0x00, b'T', 0x00, b'M', 0xff, 0xff];
        assert_eq!(parse_spn(&ucs2).as_deref(), Some("TM"));
        assert_eq!(parse_spn(&[0x00, 0xff, 0xff]), None);
    }

    #[test]
    fn names_files_by_their_path() {
        let file = File {
            path: &[0x7f10, 0x5f3a],
            id: 0x4f3a,
        };
        let msg = SimFiles::about(READ_RECORD, file);
        assert_eq!(msg.tlv(0x01), Some(&[0, 0][..]));
        let name = [0x3a, 0x4f, 6, 0x00, 0x3f, 0x10, 0x7f, 0x3a, 0x5f];
        assert_eq!(msg.tlv(0x02), Some(&name[..]));
    }

    #[test]
    fn reads_file_attributes() {
        let mut v = vec![0x58, 0x1b, 0x3a, 0x4f, 2, 28, 0, 250, 0];
        v.extend([0; 17]);
        let shape = Records {
            size: 28,
            count: 250,
        };
        assert_eq!(parse_file_attributes(&v), Some(shape));
        v[4] = 0;
        assert_eq!(parse_file_attributes(&v), None);
    }

    #[test]
    fn reads_session_slots() {
        let v = [0, 1, 0xff, 0xff, 0, 0, 0xff, 0xff, 0];
        let status = parse_card_status(&v).unwrap();
        assert_eq!((status.primary, status.secondary), (Some(2), Some(1)));
    }
}

/// EF_GID1 under ADF_USIM. Only the first group byte selects these profiles.
pub(crate) async fn group_prefix(uim: &Client) -> Result<Option<u8>, Error> {
    let mut file = 0x6f3eu16.to_le_bytes().to_vec();
    file.push(ADF_USIM_PATH.len() as u8);
    file.extend_from_slice(&ADF_USIM_PATH);
    let msg = Message::request(READ_TRANSPARENT)
        .with(0x01, [SESSION_PRIMARY_GW, 0])
        .with(0x02, file)
        .with(0x03, [0, 0, 1, 0]);
    Ok(match uim.call(msg, TIMEOUT).await?.tlv(0x11) {
        Some([1, 0, first]) => Some(*first),
        _ => None,
    })
}
