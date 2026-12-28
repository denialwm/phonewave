//! Registration, network type, operator and signal (NAS).

use std::time::Duration;

use crate::qmi::{Client, Error, INFORMATION_UNAVAILABLE, Message};

const REGISTER_INDICATIONS: u16 = 0x03;
pub const SERVING_SYSTEM: u16 = 0x24;
const GET_HOME_NETWORK: u16 = 0x25;
const SET_SELECTION_PREFERENCE: u16 = 0x33;
pub const SELECTION_PREFERENCE: u16 = 0x34;
const GET_PLMN_NAME: u16 = 0x44;
const SYSTEM_INFO: u16 = 0x4d;
pub const SYSTEM_INFO_IND: u16 = 0x4e;
pub const SIGNAL_INFO: u16 = 0x4f;
const CONFIG_SIGNAL_INFO: u16 = 0x50;
pub const SIGNAL_INFO_IND: u16 = 0x51;
pub const NETWORK_REJECT: u16 = 0x68;
const CONFIG_SIGNAL_INFO_V2: u16 = 0x6c;
const TIMEOUT: Duration = Duration::from_secs(10);

const RADIO_GSM: u8 = 4;
const RADIO_UMTS: u8 = 5;
const RADIO_LTE: u8 = 8;
const RADIO_TD_SCDMA: u8 = 9;
const RADIO_5GNR: u8 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Technology {
    None,
    G2,
    G3,
    G4,
    G5,
}

impl Technology {
    pub fn as_str(self) -> &'static str {
        match self {
            Technology::None => "none",
            Technology::G2 => "2g",
            Technology::G3 => "3g",
            Technology::G4 => "4g",
            Technology::G5 => "5g",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serving {
    /// 0 not registered, 1 registered, 2 searching, 3 denied, 4 unknown.
    pub registration: u8,
    /// 0 unknown, 1 attached, 2 detached.
    pub packet: u8,
    pub radios: Vec<u8>,
    pub roaming: Option<bool>,
    /// MCC, MNC and the network's name.
    pub plmn: Option<(u16, u16, String)>,
}

impl Serving {
    pub fn registered(&self) -> bool {
        self.registration == 1
    }

    pub fn packet_attached(&self) -> bool {
        self.packet == 1
    }

    pub fn technology(&self) -> Technology {
        if !self.registered() {
            return Technology::None;
        }
        self.radios
            .iter()
            .map(|&r| radio_technology(r))
            .max()
            .unwrap_or(Technology::None)
    }
}

/// The network type of one QMI radio interface.
pub fn radio_technology(radio: u8) -> Technology {
    match radio {
        RADIO_5GNR => Technology::G5,
        RADIO_LTE => Technology::G4,
        RADIO_UMTS | RADIO_TD_SCDMA => Technology::G3,
        RADIO_GSM => Technology::G2,
        _ => Technology::None,
    }
}

/// Decodes QMI NAS PLMN description bytes. Most modems return UTF-8/ASCII,
/// while Chinese and other non-Latin carriers often arrive as raw UTF-16LE
/// (UCS-2) bytes in `SERVING_SYSTEM` TLV `0x12`.
fn decode_plmn_name(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        let trimmed = s.trim_end_matches('\0');
        if !trimmed.chars().any(|c| c.is_control()) {
            return trimmed.to_owned();
        }
    }
    if bytes.len().is_multiple_of(2) && !bytes.is_empty() {
        let try_utf16 = |units: Vec<u16>| -> Option<String> {
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let decoded: Result<String, _> =
                char::decode_utf16(units[..end].iter().copied()).collect();
            decoded
                .ok()
                .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
        };
        let le: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if let Some(s) = try_utf16(le) {
            return s;
        }
        let be: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        if let Some(s) = try_utf16(be) {
            return s;
        }
    }
    String::from_utf8_lossy(bytes).trim_end_matches('\0').into()
}

/// Serving System, from the response or the indication of the same id.
pub fn parse_serving(msg: &Message) -> Result<Serving, Error> {
    let v = msg.tlv(0x01).ok_or(Error::Malformed("no serving system"))?;
    let n = *v.get(4).ok_or(Error::Malformed("serving system"))? as usize;
    let radios = v
        .get(5..5 + n)
        .ok_or(Error::Malformed("serving system"))?
        .to_vec();
    // Roaming indicator: 0 roaming, 1 home.
    let roaming = match msg.tlv(0x10) {
        Some(&[r]) if r <= 1 => Some(r == 0),
        _ => None,
    };
    let plmn = msg.tlv(0x12).and_then(|p| {
        let mcc = u16::from_le_bytes([*p.first()?, *p.get(1)?]);
        let mnc = u16::from_le_bytes([*p.get(2)?, *p.get(3)?]);
        let len = *p.get(4)? as usize;
        let name = decode_plmn_name(p.get(5..5 + len)?);
        Some((mcc, mnc, name))
    });
    Ok(Serving {
        registration: v[0],
        packet: v[2],
        radios,
        roaming,
        plmn,
    })
}

/// The first subscription's, whichever one `nas` is bound to.
pub async fn serving(nas: &Client) -> Result<Serving, Error> {
    parse_serving(&nas.call(Message::request(SERVING_SYSTEM), TIMEOUT).await?)
}

/// The same from System Info, without the network's name.
fn parse_system_info(msg: &Message) -> Serving {
    // Service status and system info of each radio.
    let radios = [
        (RADIO_5GNR, 0x4a, 0x4b),
        (RADIO_LTE, 0x14, 0x19),
        (RADIO_UMTS, 0x13, 0x18),
        (RADIO_GSM, 0x12, 0x17),
    ];
    let system = |&(radio, status, info): &(u8, u8, u8)| {
        // 2 service, 4 service in power save; 1 and 3 are limited, as for a
        // SIM the network does not take or one that waits for its PIN.
        if !matches!(msg.tlv(status)?.first()?, 2 | 4) {
            return None;
        }
        // Pairs of whether a value is valid and the value: the domain, the
        // capability, roaming, forbidden; the area, the cell and the last
        // reject; the network's MCC and MNC in digits.
        let info = msg.tlv(info)?;
        let valid = |at: usize| {
            (info.get(at) == Some(&1))
                .then(|| info.get(at + 1))
                .flatten()
        };
        // 1 circuit switched, 2 packet switched, 3 both, 4 camped only.
        let domain = *valid(0)?;
        if !matches!(domain, 1..=3) {
            return None;
        }
        let digits = |at: std::ops::Range<usize>| {
            let digits = info.get(at)?.split(|&b| b == 0xff).next()?;
            std::str::from_utf8(digits).ok()?.parse().ok()
        };
        let plmn = valid(19).and_then(|_| Some((digits(20..23)?, digits(23..26)?, String::new())));
        Some(Serving {
            registration: 1,
            packet: if domain & 2 != 0 { 1 } else { 2 },
            radios: vec![radio],
            roaming: valid(4).map(|&r| r != 0),
            plmn,
        })
    };
    radios.iter().find_map(system).unwrap_or(Serving {
        registration: 2,
        packet: 2,
        radios: Vec::new(),
        roaming: None,
        plmn: None,
    })
}

/// The registration of the second subscription, which `nas` is bound to:
/// Serving System answers with the first one's there.
pub async fn second_serving(nas: &Client) -> Result<Serving, Error> {
    let mut serving = parse_system_info(&nas.call(Message::request(SYSTEM_INFO), TIMEOUT).await?);
    if let Some((mcc, mnc, name)) = &mut serving.plmn {
        // A name is worth no error: the numbers stay.
        *name = plmn_name(nas, *mcc, *mnc).await.unwrap_or_default();
    }
    Ok(serving)
}

/// The name of a network.
async fn plmn_name(nas: &Client, mcc: u16, mnc: u16) -> Result<String, Error> {
    let mut plmn = mcc.to_le_bytes().to_vec();
    plmn.extend(mnc.to_le_bytes());
    let msg = Message::request(GET_PLMN_NAME).with(0x01, plmn);
    let reply = nas.call(msg, TIMEOUT).await?;
    Ok(reply
        .tlv(0x10)
        .and_then(parse_plmn_name)
        .unwrap_or_default())
}

/// The long name, else the short one. The value: the SIM provider's name as
/// encoding, length and text, then the short and the long name, each as
/// encoding, country initials, spare bits, length and text.
fn parse_plmn_name(v: &[u8]) -> Option<String> {
    let text = |encoding: u8, bytes: &[u8]| match encoding {
        0 => String::from_utf8_lossy(bytes).into_owned(),
        _ => {
            let units = bytes.chunks_exact(2);
            let units: Vec<u16> = units.map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
    };
    let name = |v: &[u8]| {
        let end = 4 + usize::from(*v.get(3)?);
        Some((text(v[0], v.get(4..end)?), end))
    };
    let names = v.get(2 + usize::from(*v.get(1)?)..)?;
    let (short, end) = name(names)?;
    let long = name(&names[end..]).map(|(long, _)| long);
    Some(long.filter(|long| !long.is_empty()).unwrap_or(short))
}

/// Signal strength, 0 to 100: RSRP on LTE and 5G, RSSI on 2G and 3G. A phone
/// with both follows LTE: 5G comes and goes beside that cell, which carries
/// the registration and the calls. 5G alone counts by itself.
pub fn parse_signal(msg: &Message) -> Option<u8> {
    let percent =
        |value: i32, low: i32, high: i32| ((value - low) * 100 / (high - low)).clamp(0, 100) as u8;
    // LTE: i8 RSSI, i8 RSRQ, i16 RSRP, i16 SNR. 5G: i16 RSRP, i16 SNR. A cell
    // the phone is not on is left out, or reads i16::MIN.
    let rsrp = |tlv: u8, at: usize| {
        let value = msg.tlv(tlv)?.get(at..at + 2)?;
        let dbm = i16::from_le_bytes([value[0], value[1]]);
        (dbm != i16::MIN && dbm < 0).then_some(dbm)
    };
    if let Some(dbm) = rsrp(0x14, 2).or_else(|| rsrp(0x17, 0)) {
        return Some(percent(dbm.into(), -140, -98));
    }
    [0x13, 0x12]
        .iter()
        .find_map(|&t| msg.tlv(t).and_then(|v| v.first()))
        .map(|&rssi| percent((rssi as i8).into(), -113, -51))
}

/// Whether the LTE cell offers an NR5G leg (NSA) and does not keep this phone
/// from it, from System Info. Android shows 5G then, with or without the leg.
pub fn parse_offers_nr5g(msg: &Message) -> bool {
    // EUTRA with NR5G availability, DCNR restriction.
    matches!(msg.tlv(0x4e), Some(&[1])) && !matches!(msg.tlv(0x4f), Some(&[1]))
}

/// The network type to show: LTE on a cell that offers an NR5G leg is 5G.
pub async fn shown_technology(nas: &Client, s: &Serving) -> Result<Technology, Error> {
    let technology = s.technology();
    if technology != Technology::G4 {
        return Ok(technology);
    }
    let reply = nas.call(Message::request(SYSTEM_INFO), TIMEOUT).await?;
    Ok(if parse_offers_nr5g(&reply) {
        Technology::G5
    } else {
        technology
    })
}

pub async fn signal(nas: &Client) -> Result<Option<u8>, Error> {
    match nas.call(Message::request(SIGNAL_INFO), TIMEOUT).await {
        Ok(reply) => Ok(parse_signal(&reply)),
        Err(Error::Qmi(INFORMATION_UNAVAILABLE)) => Ok(None),
        Err(e) => Err(e),
    }
}

pub const VOICE_CENTRIC: u32 = 1;
pub const DATA_CENTRIC: u32 = 2;
pub const VOICE_CS_PREFERRED: u32 = 2;
pub const VOICE_PS_PREFERRED: u32 = 3;
/// QMI NAS `QmiNasRatModePreference` bitmask flags (TLV `0x11`).
pub const MODE_PREF_GSM: u16 = 1 << 2;
pub const MODE_PREF_UMTS: u16 = 1 << 3;
pub const MODE_PREF_LTE: u16 = 1 << 4;
pub const MODE_PREF_5GNR: u16 = 1 << 6;
pub const MODE_PREF_AUTO_4G: u16 = MODE_PREF_GSM | MODE_PREF_UMTS | MODE_PREF_LTE;
/// Settings changed with this last until the modem restarts.
const UNTIL_POWER_CYCLE: u8 = 0;

/// User-selectable cellular RAT preference for QMI NAS System Selection Preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreferredMode {
    /// 5G NR + LTE + 3G/2G automatic.
    Auto5g,
    /// 4G LTE + 3G/2G automatic (5G NR disabled).
    Lte,
    /// 4G LTE only.
    LteOnly,
}

impl PreferredMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "5g" | "auto" => Some(Self::Auto5g),
            "4g" => Some(Self::Lte),
            "4g-only" | "lte-only" => Some(Self::LteOnly),
            _ => None,
        }
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Lte,
            2 => Self::LteOnly,
            _ => Self::Auto5g,
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Self::Auto5g => 0,
            Self::Lte => 1,
            Self::LteOnly => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto5g => "5g",
            Self::Lte => "4g",
            Self::LteOnly => "4g-only",
        }
    }

    pub fn from_mask(mask: u16) -> Self {
        if mask & MODE_PREF_5GNR != 0 {
            Self::Auto5g
        } else if mask == MODE_PREF_LTE {
            Self::LteOnly
        } else {
            Self::Lte
        }
    }

    /// The mask for this mode, from the one the modem has. Radios this does
    /// not name stay as they are; after `LteOnly` or [`Self::fast_mask`], which
    /// turned them all off, 2G and 3G come back.
    pub fn apply_to_mask(self, current: Option<u16>) -> u16 {
        let base = current
            .filter(|&mask| mask & (MODE_PREF_GSM | MODE_PREF_UMTS) != 0)
            .unwrap_or(MODE_PREF_AUTO_4G);
        match self {
            Self::Auto5g => base | MODE_PREF_LTE | MODE_PREF_5GNR,
            Self::Lte => (base | MODE_PREF_LTE) & !MODE_PREF_5GNR,
            Self::LteOnly => MODE_PREF_LTE,
        }
    }

    /// The same without 2G and 3G.
    pub fn fast_mask(self) -> u16 {
        self.apply_to_mask(None) & (MODE_PREF_LTE | MODE_PREF_5GNR)
    }
}

/// Current RAT mode preference bitmask (TLV `0x11`).
pub async fn mode_preference(nas: &Client) -> Result<Option<u16>, Error> {
    let reply = nas
        .call(Message::request(SELECTION_PREFERENCE), TIMEOUT)
        .await?;
    Ok(match reply.tlv(0x11) {
        Some(&[a, b]) => Some(u16::from_le_bytes([a, b])),
        _ => None,
    })
}

/// Prefers `mode` until the modem restarts; a modem that has it is left alone.
pub async fn set_mode_preference(nas: &Client, mode: PreferredMode) -> Result<u16, Error> {
    let current = mode_preference(nas).await?;
    let mask = mode.apply_to_mask(current);
    if current != Some(mask) {
        set_mode_mask(nas, mask).await?;
    }
    Ok(mask)
}

pub async fn set_mode_mask(nas: &Client, mask: u16) -> Result<(), Error> {
    let msg = Message::request(SET_SELECTION_PREFERENCE)
        .with(0x11, mask.to_le_bytes())
        .with(0x17, [UNTIL_POWER_CYCLE]);
    nas.call(msg, TIMEOUT).await.map(drop)
}

/// Usage (voice or data centric) and voice domain preference.
pub async fn voice_preference(nas: &Client) -> Result<(Option<u32>, Option<u32>), Error> {
    let reply = nas
        .call(Message::request(SELECTION_PREFERENCE), TIMEOUT)
        .await?;
    let word = |t| match reply.tlv(t) {
        Some(&[a, b, c, d]) => Some(u32::from_le_bytes([a, b, c, d])),
        _ => None,
    };
    Ok((word(0x1f), word(0x20)))
}

/// Sets usage and voice domain preference until the modem restarts.
pub async fn set_voice_preference(nas: &Client, usage: u32, voice: u32) -> Result<(), Error> {
    let msg = Message::request(SET_SELECTION_PREFERENCE)
        .with(0x17, [UNTIL_POWER_CYCLE])
        .with(0x21, usage.to_le_bytes())
        .with(0x23, voice.to_le_bytes());
    nas.call(msg, TIMEOUT).await.map(drop)
}

/// A registration the network refused, as 3GPP TS 24.008 and 24.301 number
/// the causes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reject {
    pub radio: u8,
    /// 1 CS, 2 PS, 3 both.
    pub domain: u8,
    pub cause: u8,
}

impl std::fmt::Display for Reject {
    /// "4G data: PS services not allowed (cause 7)".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let domain = match self.domain {
            1 => "calls and SMS",
            2 => "data",
            _ => "calls, SMS and data",
        };
        let technology = match radio_technology(self.radio) {
            Technology::None => String::new(),
            t => t.as_str().to_uppercase() + " ",
        };
        write!(
            f,
            "{technology}{domain}: {} (cause {})",
            self.cause_name(),
            self.cause
        )
    }
}

impl Reject {
    pub fn cause_name(&self) -> &'static str {
        match self.cause {
            2 => "IMSI unknown in HLR",
            3 => "illegal UE",
            5 => "IMEI not accepted",
            6 => "illegal ME",
            7 => "PS services not allowed",
            8 => "PS and non-PS services not allowed",
            9 => "UE identity cannot be derived",
            10 => "implicitly detached",
            11 => "PLMN not allowed",
            12 => "location area not allowed",
            13 => "roaming not allowed in this location area",
            14 => "PS services not allowed in this PLMN",
            15 => "no suitable cells in location area",
            17 => "network failure",
            22 => "congestion",
            _ => "other",
        }
    }
}

pub fn parse_reject(msg: &Message) -> Option<Reject> {
    let byte = |t| match msg.tlv(t) {
        Some(&[b]) => Some(b),
        _ => None,
    };
    Some(Reject {
        radio: byte(0x01)?,
        domain: byte(0x02)?,
        cause: byte(0x03)?,
    })
}

/// Asks for a Network Reject indication on every refusal, keeping the system
/// info indications.
pub async fn report_rejects(nas: &Client) -> Result<(), Error> {
    let msg = Message::request(REGISTER_INDICATIONS).with(0x21, [1, 0]);
    nas.call(msg, TIMEOUT).await.map(drop)
}

/// Asks for indications on selection preference changes, registration
/// changes, signal crossing a threshold and network rejects.
pub async fn report_changes(nas: &Client) -> Result<(), Error> {
    let msg = Message::request(REGISTER_INDICATIONS)
        .with(0x10, [1])
        .with(0x13, [1])
        .with(0x19, [1])
        .with(0x21, [1, 0]);
    nas.call(msg, TIMEOUT).await?;
    // Signal indications come only when one of these levels is crossed: RSSI
    // in dBm for 2G and 3G, RSRP in dBm for LTE.
    let mut rssi = vec![4];
    rssi.extend([-105i8, -95, -85, -75].map(|t| t as u8));
    let mut rsrp = vec![4];
    for t in [-130i16, -119, -108, -98] {
        rsrp.extend(t.to_le_bytes());
    }
    let msg = Message::request(CONFIG_SIGNAL_INFO)
        .with(0x10, rssi)
        .with(0x16, rsrp);
    nas.call(msg, TIMEOUT).await?;
    // Configure 5G NR RSRP threshold reporting (TLV 0x35) via Config Signal
    // Info v2 when the modem supports it; v2 thresholds are in 0.1 dBm units.
    // Ignore QMI errors on LTE-only modems that do not implement v2.
    let mut nr5g_rsrp = vec![4];
    for t in [-1300i16, -1190, -1080, -980] {
        nr5g_rsrp.extend(t.to_le_bytes());
    }
    let v2 = Message::request(CONFIG_SIGNAL_INFO_V2).with(0x35, nr5g_rsrp);
    match nas.call(v2, TIMEOUT).await {
        Ok(_) | Err(Error::Qmi(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// The SIM's home network, MCC and MNC.
pub async fn home_network(nas: &Client) -> Result<Option<(u16, u16)>, Error> {
    let reply = nas
        .call(Message::request(GET_HOME_NETWORK), TIMEOUT)
        .await?;
    Ok(reply.tlv(0x01).and_then(|v| {
        let mcc = u16::from_le_bytes([*v.first()?, *v.get(1)?]);
        let mnc = u16::from_le_bytes([*v.get(2)?, *v.get(3)?]);
        Some((mcc, mnc))
    }))
}

/// The SIM's reject state: 0 unavailable, 1 available, 2 CS invalid, 3 PS
/// invalid, 4 both invalid. The modem stops trying an invalid domain until the
/// radio goes off and on.
pub async fn sim_reject_state(nas: &Client) -> Result<Option<u32>, Error> {
    let reply = nas.call(Message::request(SYSTEM_INFO), TIMEOUT).await?;
    Ok(match reply.tlv(0x27) {
        Some(&[a, b, c, d]) => Some(u32::from_le_bytes([a, b, c, d])),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indication(tlvs: &[(u8, &[u8])]) -> Message {
        tlvs.iter()
            .fold(Message::request(SERVING_SYSTEM), |m, &(t, v)| m.with(t, v))
    }

    /// As the Xiaomi 17's modem answered on 2026-12-29, area and cell zeroed.
    const SECOND_ON_3G: &[u8] =
        b"\x01\x01\x01\x03\x01\x00\x01\x00\x01\0\0\x01\0\0\0\0\x00\x00\x00\x01222\x35\x30\xff";
    const FIRST_ON_LTE: &[u8] =
        b"\x01\x03\x01\x03\x01\x00\x01\x00\x00\0\0\x01\0\0\0\0\x00\x00\x00\x01222\x35\x30\xff";

    #[test]
    fn reads_registration_from_system_info() {
        let calls_only = parse_system_info(&indication(&[
            (0x12, &[0, 0, 0]),
            (0x13, &[2, 2, 0]),
            (0x14, &[0, 0, 0]),
            (0x18, SECOND_ON_3G),
        ]));
        assert!(calls_only.registered());
        assert!(!calls_only.packet_attached());
        assert_eq!(calls_only.technology(), Technology::G3);
        assert_eq!(calls_only.roaming, Some(false));
        assert_eq!(calls_only.plmn, Some((222, 50, String::new())));

        let lte = parse_system_info(&indication(&[(0x14, &[2, 2, 0]), (0x19, FIRST_ON_LTE)]));
        assert!(lte.registered() && lte.packet_attached());
        assert_eq!(lte.technology(), Technology::G4);
    }

    #[test]
    fn limited_service_is_not_registered() {
        // A SIM that waits for its PIN, or for its turn on the radio.
        let mut camped = FIRST_ON_LTE.to_vec();
        camped[1] = 4;
        for (status, info) in [([1, 3, 0], camped.as_slice()), ([1, 2, 0], FIRST_ON_LTE)] {
            let s = parse_system_info(&indication(&[(0x14, &status), (0x19, info)]));
            assert!(!s.registered() && !s.packet_attached());
            assert_eq!(s.technology(), Technology::None);
        }
        let s = parse_system_info(&indication(&[(0x14, &[2, 2, 0]), (0x19, &camped)]));
        assert!(!s.registered());
        assert!(!parse_system_info(&indication(&[])).registered());
    }

    #[test]
    fn reads_a_network_name() {
        let iliad = b"\x00\x05Iliad\x00\x00\x05\x05Iliad\x00\x00\x05\x05Iliad";
        assert_eq!(parse_plmn_name(iliad).as_deref(), Some("Iliad"));
        let short = b"\x00\x00\x00\x00\x00\x03Abc\x00\x00\x00\x00";
        assert_eq!(parse_plmn_name(short).as_deref(), Some("Abc"));
        let ucs2 = b"\x00\x00\x00\x00\x00\x00\x01\x00\x00\x04A\0\xe9\0";
        assert_eq!(parse_plmn_name(ucs2).as_deref(), Some("A\u{e9}"));
        assert_eq!(parse_plmn_name(b"\x00\x05Il"), None);
    }

    #[test]
    fn reads_lte_registration() {
        let mut plmn = vec![222, 0, 50, 0, 5];
        plmn.extend_from_slice(b"iliad");
        let msg = indication(&[
            (0x01, &[1, 1, 1, 1, 1, RADIO_LTE]),
            (0x10, &[1]),
            (0x12, &plmn),
        ]);
        let s = parse_serving(&msg).unwrap();
        assert!(s.registered() && s.packet_attached());
        assert_eq!(s.technology(), Technology::G4);
        assert_eq!(s.roaming, Some(false));
        assert_eq!(s.plmn, Some((222, 50, "iliad".into())));
    }

    #[test]
    fn unregistered_has_no_technology() {
        let s = parse_serving(&indication(&[(0x01, &[2, 0, 0, 0, 1, RADIO_GSM])])).unwrap();
        assert_eq!(s.technology(), Technology::None);
    }

    #[test]
    fn signal_prefers_lte_rsrp() {
        // RSRP -119 dBm, halfway between -140 and -98.
        let lte = Message::request(SIGNAL_INFO).with(0x14, [0xc0, 0xf6, 0x89, 0xff, 0, 0]);
        assert_eq!(parse_signal(&lte), Some(50));
        let gsm = Message::request(SIGNAL_INFO).with(0x12, [(-82i8) as u8]);
        assert_eq!(parse_signal(&gsm), Some(50));
        assert_eq!(parse_signal(&Message::request(SIGNAL_INFO)), None);
    }

    #[test]
    fn signal_reads_nr5g_rsrp_and_ignores_unavailable_sentinel() {
        // 5G SA: RSRP -119 dBm (50%), SNR 12.0 dB.
        let mut nr = Vec::new();
        nr.extend((-119i16).to_le_bytes());
        nr.extend((120i16).to_le_bytes());
        let sa = Message::request(SIGNAL_INFO).with(0x17, nr);
        assert_eq!(parse_signal(&sa), Some(50));

        // Beside LTE at -119 dBm, a strong 5G cell does not count.
        let mut strong = Vec::new();
        strong.extend((-85i16).to_le_bytes());
        strong.extend((200i16).to_le_bytes());
        let both = Message::request(SIGNAL_INFO)
            .with(0x14, [0xc0, 0xf6, 0x89, 0xff, 0, 0])
            .with(0x17, strong);
        assert_eq!(parse_signal(&both), Some(50));

        // Without a value for LTE it does.
        let mut alone = Vec::new();
        alone.extend((-85i16).to_le_bytes());
        alone.extend((200i16).to_le_bytes());
        let alone = Message::request(SIGNAL_INFO)
            .with(0x14, [0, 0, 0x00, 0x80, 0, 0])
            .with(0x17, alone);
        assert_eq!(parse_signal(&alone), Some(100));

        // 5G NR sentinel i16::MIN (-32768) falls back to LTE RSRP.
        let mut unavail = Vec::new();
        unavail.extend(i16::MIN.to_le_bytes());
        unavail.extend(i16::MIN.to_le_bytes());
        let nsa_idle = Message::request(SIGNAL_INFO)
            .with(0x14, [0xc0, 0xf6, 0x89, 0xff, 0, 0])
            .with(0x17, unavail.as_slice());
        assert_eq!(parse_signal(&nsa_idle), Some(50));
        assert_eq!(
            parse_signal(&Message::request(SIGNAL_INFO).with(0x17, unavail)),
            None
        );
    }

    #[test]
    fn lte_offering_nr5g() {
        let info = |tlvs: &[(u8, &[u8])]| {
            tlvs.iter()
                .fold(Message::request(SYSTEM_INFO), |m, &(t, v)| m.with(t, v))
        };
        assert!(parse_offers_nr5g(&info(&[(0x4e, &[1]), (0x4f, &[0])])));
        assert!(parse_offers_nr5g(&info(&[(0x4e, &[1])])));
        assert!(!parse_offers_nr5g(&info(&[(0x4e, &[1]), (0x4f, &[1])])));
        assert!(!parse_offers_nr5g(&info(&[(0x4e, &[0]), (0x4f, &[0])])));
        assert!(!parse_offers_nr5g(&info(&[])));
    }

    #[test]
    fn reads_a_reject() {
        let msg = Message::request(NETWORK_REJECT)
            .with(0x01, [RADIO_LTE])
            .with(0x02, [2])
            .with(0x03, [7]);
        let r = parse_reject(&msg).unwrap();
        assert_eq!((r.domain, r.cause_name()), (2, "PS services not allowed"));
        assert_eq!(r.to_string(), "4G data: PS services not allowed (cause 7)");
    }

    #[test]
    fn preferred_mode_masks_toggle_5gnr_cleanly() {
        assert_eq!(PreferredMode::parse("5g"), Some(PreferredMode::Auto5g));
        assert_eq!(PreferredMode::parse("auto"), Some(PreferredMode::Auto5g));
        assert_eq!(PreferredMode::parse("4g"), Some(PreferredMode::Lte));
        assert_eq!(
            PreferredMode::parse("4g-only"),
            Some(PreferredMode::LteOnly)
        );
        assert_eq!(PreferredMode::parse("invalid"), None);

        let full = MODE_PREF_AUTO_4G | MODE_PREF_5GNR | 0x0003;
        let lte = PreferredMode::Lte.apply_to_mask(Some(full));
        assert_eq!(lte & MODE_PREF_5GNR, 0);
        assert_ne!(lte & MODE_PREF_LTE, 0);
        assert_eq!(PreferredMode::from_mask(lte), PreferredMode::Lte);

        let back_5g = PreferredMode::Auto5g.apply_to_mask(Some(lte));
        assert_eq!(back_5g, full);
        assert_eq!(PreferredMode::from_mask(back_5g), PreferredMode::Auto5g);

        let only = PreferredMode::LteOnly.apply_to_mask(Some(full));
        assert_eq!(only, MODE_PREF_LTE);
        assert_eq!(PreferredMode::from_mask(only), PreferredMode::LteOnly);
        // And back: calls need 2G and 3G where VoLTE does not work.
        assert_eq!(
            PreferredMode::Auto5g.apply_to_mask(Some(only)),
            MODE_PREF_AUTO_4G | MODE_PREF_5GNR
        );
        assert_eq!(
            PreferredMode::Lte.apply_to_mask(Some(only)),
            MODE_PREF_AUTO_4G
        );

        // While a new main SIM registers, and back.
        let fast = PreferredMode::Auto5g.fast_mask();
        assert_eq!(fast, MODE_PREF_LTE | MODE_PREF_5GNR);
        assert_eq!(PreferredMode::Lte.fast_mask(), MODE_PREF_LTE);
        assert_eq!(PreferredMode::LteOnly.fast_mask(), MODE_PREF_LTE);
        assert_eq!(
            PreferredMode::Auto5g.apply_to_mask(Some(fast)),
            MODE_PREF_AUTO_4G | MODE_PREF_5GNR
        );
    }

    #[test]
    fn decodes_utf16le_chinese_operator_names() {
        let cases = [
            (460u16, 1u16, "中国联通"),
            (460u16, 0u16, "中国移动"),
            (460u16, 11u16, "中国电信"),
        ];
        for (mcc, mnc, expected) in cases {
            let mut raw = Vec::new();
            for u in expected.encode_utf16() {
                raw.extend(u.to_le_bytes());
            }
            let mut plmn = Vec::new();
            plmn.extend(mcc.to_le_bytes());
            plmn.extend(mnc.to_le_bytes());
            plmn.push(raw.len() as u8);
            plmn.extend_from_slice(&raw);
            let msg = indication(&[
                (0x01, &[1, 1, 1, 1, 1, RADIO_5GNR]),
                (0x10, &[1]),
                (0x12, &plmn),
            ]);
            let s = parse_serving(&msg).unwrap();
            assert_eq!(s.plmn, Some((mcc, mnc, expected.into())));
        }
        assert_eq!(decode_plmn_name(b"China Unicom\0"), "China Unicom");
    }
}
