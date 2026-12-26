//! The SIT messages dmail uses, written by hand. Offsets are payload offsets:
//! after the 12-byte header of a response, after the 8-byte header of an
//! indication.
//!
//! The ids and layouts are facts from the stock RIL's SIT library
//! (`vendor.radio.protocol.sit.stream.so`): each one names the builder or
//! adapter it is from. They were found and checked live for a ModemManager
//! plugin for this modem (pixel6-mainline-nura, temp/modemmanager), and
//! dmail's phase 3a runs on the Pixel 6.

pub mod id {
    pub const GET_SIM_STATUS: u16 = 0x0200;
    pub const IND_SIM_STATUS_CHANGED: u16 = 0x0210;
    pub const CLOSE_SIM_CHANNEL: u16 = 0x020e;
    pub const TRANSMIT_SIM_APDU_CHANNEL: u16 = 0x020f;
    pub const OPEN_SIM_CHANNEL_WITH_P2: u16 = 0x0247;
    pub const OPEN_SIM_CHANNEL: u16 = 0x020d;
    pub const IND_SIM_SLOT_STATUS_CHANGED: u16 = 0x024e;
    pub const SET_LOGICAL_TO_PHYSICAL_SLOT_MAPPING: u16 = 0x0250;
    pub const GET_IMSI: u16 = 0x0400;
    pub const SETUP_DATA_CALL: u16 = 0x0600;
    pub const DEACT_DATA_CALL: u16 = 0x0601;
    pub const GET_DATA_CALL_LIST: u16 = 0x0602;
    pub const SET_INITIAL_ATTACH_APN: u16 = 0x0603;
    pub const IND_DATA_CALL_LIST_CHANGED: u16 = 0x0604;
    pub const SET_DATA_PROFILE: u16 = 0x0613;
    pub const SET_PDN_IP_ADDRESS: u16 = 0x0616;
    pub const GET_CS_REG_STATE: u16 = 0x0700;
    pub const GET_PS_REG_STATE: u16 = 0x0701;
    pub const GET_OPERATOR: u16 = 0x0702;
    pub const SET_PREFERRED_NTW_TYPE: u16 = 0x070a;
    pub const IND_NTW_STATE_CHANGED: u16 = 0x070e;
    pub const SET_PS_SERVICE: u16 = 0x0710;
    pub const GET_PS_SERVICE: u16 = 0x0711;
    pub const SET_MOBILE_DATA_STATE: u16 = 0x0625;
    pub const SET_NR_MODE: u16 = 0x0748;
    pub const GET_NR_MODE: u16 = 0x0749;
    pub const IND_REGISTRATION_FAILED: u16 = 0x074a;
    pub const SET_RADIO_POWER: u16 = 0x0800;
    pub const GET_RADIO_POWER: u16 = 0x0801;
    pub const IND_RADIO_STATE_CHANGED: u16 = 0x0802;
    pub const IND_PHONE_RESET: u16 = 0x0804;
    pub const IND_MODEM_RESTART: u16 = 0x0805;
    pub const GET_SIGNAL_STRENGTH: u16 = 0x0900;
    pub const IND_SIGNAL_STRENGTH: u16 = 0x0906;
    pub const SET_VOICE_OPERATION: u16 = 0x091a;
    // Call audio, the CP's half: see calls.rs.
    pub const SET_MUTE: u16 = 0x0a00;
    pub const SET_AUDIOPATH: u16 = 0x0a05;
    pub const SET_AUDIO_CLK: u16 = 0x0a0a;
    // SMS: see sms.rs.
    pub const SEND_SMS: u16 = 0x0100;
    pub const SEND_SMS_EXPECT_MORE: u16 = 0x0101;
    pub const SEND_SMS_ACK: u16 = 0x0102;
    pub const GET_SMSC_ADDR: u16 = 0x0108;
    pub const SEND_SMS_MEM_STATUS: u16 = 0x010a;
    pub const IND_NEW_SMS: u16 = 0x010c;
    pub const IND_NEW_SMS_STATUS_REPORT: u16 = 0x010d;
    pub const SET_IND_FILTER: u16 = 0x0928;
    pub const SET_CP_CARRIER_CONFIG: u16 = 0x4600;
    pub const IND_CP_CARRIER_CONFIG_STATUS: u16 = 0x4601;
    pub const IND_CP_CARRIER_SIM_INFO: u16 = 0x4602;
    // AIMS, the CP's IMS stack: the stock ShannonIms app's requests, which
    // rild passes through as they are.
    pub const AIMS_HIDDEN_MENU: u16 = 0x0d07;
    pub const AIMS_ADD_PDN_INFO: u16 = 0x0d08;
    pub const AIMS_DEL_PDN_INFO: u16 = 0x0d38;
    pub const AIMS_STACK_START: u16 = 0x0d39;
    pub const AIMS_STACK_STOP: u16 = 0x0d3a;
    pub const IND_AIMS_REGISTRATION: u16 = 0x0d05;
    pub const AIMS_DIAL: u16 = 0x0d00;
    pub const IND_AIMS_CALL_RING: u16 = 0x0d01;
    pub const AIMS_ANSWER: u16 = 0x0d02;
    pub const AIMS_HANGUP: u16 = 0x0d03;
    pub const IND_AIMS_CALL_STATUS: u16 = 0x0d04;
    pub const AIMS_CALL_MANAGE: u16 = 0x0d09;
    pub const AIMS_SEND_DTMF: u16 = 0x0d0a;
    pub const IND_AIMS_CALL_MANAGE: u16 = 0x0d31;
    pub const AIMS_SEND_SMS: u16 = 0x0d1b;
    pub const AIMS_SEND_SMS_EXPECT_MORE: u16 = 0x0d1c;
    pub const AIMS_SEND_SMS_ACK: u16 = 0x0d1d;
    pub const IND_AIMS_NEW_SMS: u16 = 0x0d1e;
    pub const IND_AIMS_NEW_SMS_STATUS_REPORT: u16 = 0x0d20;
}

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

fn le32(p: &[u8], at: usize) -> Option<u32> {
    p.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// A fixed-size text field: up to the first NUL, `#` and space padding
/// dropped. None if empty or not UTF-8.
pub fn text(field: &[u8]) -> Option<String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let s = std::str::from_utf8(&field[..end]).ok()?;
    let s = s.trim_end_matches(['#', ' ']);
    (!s.is_empty()).then(|| s.to_string())
}

/// `u8 length` then the digits (GET_IMSI's answer).
pub fn digits(p: &[u8]) -> Option<String> {
    let n = *p.first()? as usize;
    text(p.get(1..1 + n)?)
}

/// GET_IMSI (BuildGetImsi): u8 AID length, AID[16]; empty means the
/// current application.
pub fn get_imsi() -> [u8; 17] {
    [0; 17]
}

/// SET_LOGICAL_TO_PHYSICAL_SLOT_MAPPING: u8 count, physical slot per logical
/// slot [4]. On the Pixel 7 Pro the tray SIM is physical slot 1 and the
/// soldered eUICC is slot 0: mapped the other way round, the CP serves the
/// eUICC (no USIM application unless it has a profile) on logical slot 0,
/// which is the SIT port dmail serves. The tray SIM to logical slot 0, the
/// second logical slot to the eUICC.
pub fn slot_map(s5300: bool) -> [u8; 5] {
    if s5300 { [2, 1, 0, 0, 0] } else { [2, 0, 1, 0, 0] }
}

/// SET_RADIO_POWER: u32 state (1 off, 2 on), then two zero bytes.
pub fn radio_power(on: bool) -> [u8; 6] {
    [if on { 2 } else { 1 }, 0, 0, 0, 0, 0]
}

/// SIT_SET_MOBILE_DATA_STATE: two boolean bytes (data allowed, roaming
/// allowed), as built by the stock ProtocolNetworkBuilder.
pub fn mobile_data_state(enabled: bool, roaming: bool) -> [u8; 2] {
    [u8::from(enabled), u8::from(roaming)]
}

/// GET_PS_SERVICE: one byte, 1 allowed and 0 not allowed.
pub fn ps_service(p: &[u8]) -> Option<u8> {
    p.first().copied()
}

/// GET_RADIO_POWER: u32, 0 off, 1 unavailable, 2 to 10 on.
pub fn radio_on(p: &[u8]) -> Option<bool> {
    le32(p, 0).map(|v| v >= 2)
}

/// SET_IND_FILTER: every indication.
pub const IND_FILTER_ALL: [u8; 4] = [0xff; 4];

/// PDP types in data calls and the attach APN.
pub const PDP_IPV4V6: u8 = 3;

/// SET_INITIAL_ATTACH_APN (ProtocolPsBuilder): a 0xfb-byte frame. Frame
/// offsets: 0x0c cid, 0x0d RAT (14, LTE), 0x0e 1, 0x0f APN type (0), 0x10
/// APN [101], 0xd9 auth (0, none), 0xda PDP type, again at 0xf8. An empty
/// APN leaves it to the network.
pub fn attach_apn(cid: u8, apn: &str, pdp: u8) -> Vec<u8> {
    let mut p = vec![0u8; 0xfb - 12];
    let at = |frame: usize| frame - 12;
    p[at(0x0c)] = cid;
    p[at(0x0d)] = 14;
    p[at(0x0e)] = 1;
    let apn = &apn.as_bytes()[..apn.len().min(100)];
    p[at(0x10)..at(0x10) + apn.len()].copy_from_slice(apn);
    p[at(0xda)] = pdp;
    p[at(0xf8)] = pdp;
    p
}

/// SETUP_DATA_CALL, the 0x27e-byte frame used by dmail's tested Shannon
/// path: the APN record, no slice at 0xfc and 0x101, match-all allowed at
/// 0x105, and a DNN traffic descriptor at 0x106/0x10a.
pub fn setup_data_call(cid: u8, apn: &str, pdp: u8) -> Vec<u8> {
    setup_call(cid, apn, pdp, 0, 0)
}

/// SIT's APN type for IMS, at frame offset 0x0f.
const APN_TYPE_IMS: u8 = 1;

/// SETUP_DATA_CALL for the IMS PDN: the v2 frame with APN type IMS and the
/// P-CSCF addresses asked for (0xdb, the PDP type they come in), which the
/// CP's IMS stack needs to register.
pub fn setup_ims_call(cid: u8, apn: &str, pdp: u8) -> Vec<u8> {
    setup_call(cid, apn, pdp, APN_TYPE_IMS, pdp)
}

fn setup_call(cid: u8, apn: &str, pdp: u8, apn_type: u8, pcscf: u8) -> Vec<u8> {
    let mut p = vec![0u8; 0x27e - 12];
    let at = |frame: usize| frame - 12;
    p[at(0x0c)] = cid;
    p[at(0x0d)] = 14;
    p[at(0x0e)] = 1;
    p[at(0x0f)] = apn_type;
    let apn = &apn.as_bytes()[..apn.len().min(100)];
    p[at(0x10)..at(0x10) + apn.len()].copy_from_slice(apn);
    p[at(0xda)] = pdp;
    p[at(0xdb)] = pcscf;
    p[at(0xf5)] = 1;
    p[at(0xfc)..at(0x100)].fill(0xff);
    p[at(0x101)..at(0x105)].fill(0xff);
    p[at(0x105)] = 1;
    p[at(0x106)] = 2;
    p[at(0x10a)..at(0x10a) + apn.len()].copy_from_slice(apn);
    p
}

/// DEACT_DATA_CALL: u8 cid, u8 reason (0, normal).
pub fn deact_data_call(cid: u8) -> [u8; 2] {
    [cid, 0]
}

/// SIT_SET_PDN_IP_ADDRESS: `{u8 cid, u8 family, u32 IPv4, 16-byte IPv6}`.
/// The stock ProtocolPsBuilder uses family 2 for IPv4 and 1 for IPv6; the
/// unused address family remains zero-filled.
pub fn pdn_ip_address(cid: u8, address: IpAddr) -> [u8; 22] {
    let mut p = [0; 22];
    p[0] = cid;
    match address {
        IpAddr::V4(a) => {
            p[1] = 2;
            p[2..6].copy_from_slice(&a.octets());
        }
        IpAddr::V6(a) => {
            p[1] = 1;
            p[6..22].copy_from_slice(&a.octets());
        }
    }
    p
}

/// One data call, as SETUP_DATA_CALL answers and GET_DATA_CALL_LIST lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataCall {
    /// The network's or the CP's cause when it failed; 0 when up.
    pub fail_cause: u16,
    pub cid: u8,
    pub active: bool,
    pub pdp: u8,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    pub dns4: Vec<Ipv4Addr>,
    pub dns6: Vec<Ipv6Addr>,
    /// The IMS servers (P-CSCFs): only an IMS PDN has them.
    pub pcscf4: Vec<Ipv4Addr>,
    pub pcscf6: Vec<Ipv6Addr>,
    /// 0 when the network gave none.
    pub mtu: u16,
}

/// The shortest data call record: up to the MTU.
const DATA_CALL_MIN: usize = 0x81;

fn ipv4_at(p: &[u8], at: usize) -> Option<Ipv4Addr> {
    let b: [u8; 4] = p.get(at..at + 4)?.try_into().ok()?;
    (b != [0; 4]).then(|| Ipv4Addr::from(b))
}

fn ipv6_at(p: &[u8], at: usize) -> Option<Ipv6Addr> {
    let b: [u8; 16] = p.get(at..at + 16)?.try_into().ok()?;
    (b != [0; 16]).then(|| Ipv6Addr::from(b))
}

/// A data call record (ProtocolPsDataCallListAdapter): 0 u16 fail cause, 2
/// cid, 3 active, 4 PDP type, 5 IPv4 [4], 9 IPv6 [16], DNS 0x1a v4, 0x1e
/// v6, 0x2e v4, 0x32 v6, P-CSCF v4 [3] at 0x43, v6 [3] at 0x4f, 0x7f u16
/// MTU. Addresses in network order.
pub fn data_call(p: &[u8]) -> Option<DataCall> {
    if p.len() < DATA_CALL_MIN {
        return None;
    }
    Some(DataCall {
        fail_cause: u16::from_le_bytes([p[0], p[1]]),
        cid: p[2],
        active: p[3] != 0,
        pdp: p[4],
        ipv4: ipv4_at(p, 0x05),
        ipv6: ipv6_at(p, 0x09),
        dns4: [0x1a, 0x2e]
            .iter()
            .filter_map(|&at| ipv4_at(p, at))
            .collect(),
        dns6: [0x1e, 0x32]
            .iter()
            .filter_map(|&at| ipv6_at(p, at))
            .collect(),
        pcscf4: (0..3).filter_map(|i| ipv4_at(p, 0x43 + 4 * i)).collect(),
        pcscf6: (0..3).filter_map(|i| ipv6_at(p, 0x4f + 16 * i)).collect(),
        mtu: u16::from_le_bytes([p[0x7f], p[0x80]]),
    })
}

/// GET_DATA_CALL_LIST and IND_DATA_CALL_LIST_CHANGED: u8 count, then the
/// records. Their size depends on the newest request version the CP has
/// seen (0x118 after v1 setups only, 0x124 after a v2 one), so it comes
/// from the length. The record of `cid`, if listed.
pub fn find_data_call(p: &[u8], cid: u8) -> Option<DataCall> {
    let count = usize::from(*p.first()?);
    if count == 0 {
        return None;
    }
    let stride = (p.len() - 1) / count;
    if stride < DATA_CALL_MIN {
        return None;
    }
    p[1..1 + count * stride]
        .chunks_exact(stride)
        .filter(|r| r[2] == cid)
        .find_map(data_call)
}

/// SET_DATA_PROFILE (ProtocolPsBuilder::BuildSetDataProfile): a 0xf6-byte
/// frame. Frame offsets: 0x0c u32 profile id, 0x10 APN [101], 0x75 PDP,
/// 0x76 roaming PDP, 0xe9 enabled, 0xea u32 APN types (Android's bitmap).
pub fn data_profile(id: u32, apn: &str, apn_types: u32, attach: bool) -> Vec<u8> {
    let mut p = vec![0u8; 0xf6 - 12];
    let at = |frame: usize| frame - 12;
    p[at(0x0c)..at(0x0c) + 4].copy_from_slice(&id.to_le_bytes());
    let apn = &apn.as_bytes()[..apn.len().min(100)];
    p[at(0x10)..at(0x10) + apn.len()].copy_from_slice(apn);
    p[at(0x75)] = PDP_IPV4V6;
    p[at(0x76)] = PDP_IPV4V6;
    p[at(0xe9)] = 1;
    let types = apn_types | if attach { 0x100 } else { 0 };
    p[at(0xea)..at(0xea) + 4].copy_from_slice(&types.to_le_bytes());
    p
}

/// IMS profile (profile id 2, APN type IMS). Verizon attaches on its IMS APN.
pub fn ims_data_profile(apn: &str, attach: bool) -> Vec<u8> {
    data_profile(2, apn, 0x40, attach)
}

/// SET_CP_CARRIER_CONFIG (ProtocolMiscBuilder::BuildSetCpCarrierConfig):
/// u32 length, the confpack's path as the CP sees it [256], u32 length, the
/// manifest, a raw SHA-1 [256].
pub fn carrier_config(confpack: &str, manifest: &[u8; 20]) -> Vec<u8> {
    let mut p = vec![0u8; 2 * (4 + 256)];
    let path = &confpack.as_bytes()[..confpack.len().min(255)];
    p[..4].copy_from_slice(&(path.len() as u32).to_le_bytes());
    p[4..4 + path.len()].copy_from_slice(path);
    p[260..264].copy_from_slice(&20u32.to_le_bytes());
    p[264..284].copy_from_slice(manifest);
    p
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierStatus {
    /// `00 00 00 00 02 ..`: the CP is reading the confseqs over RFS.
    Loading,
    /// `01 ..`
    Loaded,
    /// All zeros: this CP boot has the config already.
    Unchanged,
    Other,
}

/// IND_CP_CARRIER_CONFIG_STATUS.
pub fn carrier_status(p: &[u8]) -> CarrierStatus {
    match p {
        [0, _, _, _, 2, ..] => CarrierStatus::Loading,
        [1, ..] => CarrierStatus::Loaded,
        p if p.iter().all(|&b| b == 0) => CarrierStatus::Unchanged,
        _ => CarrierStatus::Other,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimStatus {
    /// 0 absent, 1 present, 2 error.
    pub card: u8,
    /// The first application's state: 5 ready, 2 PIN, 3 PUK.
    pub app: Option<u8>,
    pub pin1_retries: u8,
}

pub const CARD_PRESENT: u8 = 1;
pub const APP_PIN: u8 = 2;
pub const APP_PUK: u8 = 3;
pub const APP_READY: u8 = 5;

/// GET_SIM_STATUS (ProtocolSimStatusAdapter): 0 card state, 1 universal PIN
/// state, 2 application count, then 63-byte application records from 3: 0
/// type, 1 state, ..., 0x39 PIN1 state, 0x3b PIN1 retries.
pub fn sim_status(p: &[u8]) -> Option<SimStatus> {
    let (&card, &count) = (p.first()?, p.get(2)?);
    let app = (count > 0).then(|| p.get(3..3 + 63)).flatten();
    Some(SimStatus {
        card,
        app: app.map(|a| a[1]),
        pin1_retries: app.map_or(0, |a| a[0x3b]),
    })
}

/// The S5300 refuses the P2 variant with SW 6B00. Other SIT devices
/// use the original 18-byte request with P2 = 0.
pub fn open_usim_channel(s5300: bool) -> (u16, Vec<u8>) {
    let (command, size) = if s5300 {
        (id::OPEN_SIM_CHANNEL, 17)
    } else {
        (id::OPEN_SIM_CHANNEL_WITH_P2, 18)
    };
    let mut p = vec![0; size];
    p[..8].copy_from_slice(&[7, 0xa0, 0x00, 0x00, 0x00, 0x87, 0x10, 0x02]);
    (command, p)
}

/// OPEN_SIM_CHANNEL's answer: u32 channel, then u8 SW1, u8 SW2 (the stock
/// adapter's GetSessionID reads the first payload word; `03 00 00 00 90 00`
/// is channel 3, SW 9000).
pub fn channel(p: &[u8]) -> Option<u32> {
    le32(p, 0)
}

/// TRANSMIT_SIM_APDU_CHANNEL: u32 each for channel, CLA, INS, P1, P2, P3,
/// then u16 data length, the data, zeros up to 0x1a + 2 * length bytes.
pub fn apdu(channel: u32, ins: u8, p1: u8, p2: u8, p3: u8, data: &[u8]) -> Vec<u8> {
    // ISO 7816-4: channels 0-3 in the low bits, 4-19 in the extended form.
    let cla = if channel < 4 {
        channel
    } else {
        0x40 | (channel - 4)
    };
    let mut p = Vec::with_capacity(0x1a + 2 * data.len());
    for v in [channel, cla, ins.into(), p1.into(), p2.into(), p3.into()] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p.extend_from_slice(&(data.len() as u16).to_le_bytes());
    p.extend_from_slice(data);
    p.resize(0x1a + 2 * data.len(), 0);
    p
}

/// TRANSMIT_SIM_APDU_CHANNEL's answer: SW1, SW2, u16 length, data.
pub fn apdu_answer(p: &[u8]) -> Option<(u16, &[u8])> {
    let sw = u16::from_be_bytes([*p.first()?, *p.get(1)?]);
    let n = u16::from_le_bytes([*p.get(2)?, *p.get(3)?]) as usize;
    Some((sw, &p[4..(4 + n).min(p.len())]))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegState {
    /// Android RIL RegState.
    pub state: u8,
    pub reject_cause: u8,
    /// SIT's RAT number.
    pub rat: u8,
}

/// GET_CS_REG_STATE (ProtocolNetVoiceRegStateAdapter): 0 state, 1 reject
/// cause, 2 RAT. GET_PS_REG_STATE (ProtocolNetDataRegStateAdapter): 0
/// state, 1 reject cause, 3 RAT.
pub fn reg_state(p: &[u8], ps: bool) -> Option<RegState> {
    if p.len() < if ps { 0x19 } else { 0x18 } {
        return None;
    }
    Some(RegState {
        state: p[0],
        reject_cause: p[1],
        rat: p[if ps { 3 } else { 2 }],
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    NotSearching,
    Home,
    Searching,
    Denied,
    Roaming,
    Unknown,
}

/// Android RIL RegState; 10, 12, 13 and 14 are the emergency-only forms.
pub fn reg(state: u8) -> Reg {
    match state {
        0 | 10 => Reg::NotSearching,
        1 => Reg::Home,
        2 | 12 => Reg::Searching,
        3 | 13 => Reg::Denied,
        5 => Reg::Roaming,
        _ => Reg::Unknown,
    }
}

/// SIT's RAT numbers as dmail's network types. The stock library maps them
/// onto Android's radio technologies: the same number for 1 to 18, 19
/// HSDPA, 20 LTE CA, 21 NR.
pub fn technology(rat: u8) -> &'static str {
    match rat {
        1 | 2 | 16 => "2g",
        3 | 9..=11 | 15 | 17 | 19 => "3g",
        14 | 20 => "4g",
        21 => "5g",
        _ => "none",
    }
}

/// GET_OPERATOR: PLMN [6], `#`-padded, short name [32], long name [64].
pub fn operator(p: &[u8]) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let plmn = text(p.get(..6)?);
    let short = p.get(6..0x26).and_then(text);
    let long = p.get(0x26..0x66).and_then(text);
    Some((plmn, short, long))
}

/// IND_SIGNAL_STRENGTH and GET_SIGNAL_STRENGTH's answer: the LTE block at
/// 0x3e, u32 each in Android's order: signal strength (ASU), RSRP, RSRQ,
/// RSSNR, CQI, timing advance. RSRP is -dBm. The other RATs' blocks are not
/// decoded yet. Returns 0-100, linear over RSRP's -140 to -44 dBm; None
/// without a valid RSRP.
pub fn lte_signal(p: &[u8]) -> Option<u8> {
    let rsrp = le32(p, 0x42)?;
    if !(44..=140).contains(&rsrp) {
        return None;
    }
    Some(((140 - rsrp) * 100 / 96) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fields() {
        assert_eq!(text(b"311480").as_deref(), Some("311480"));
        assert_eq!(text(b"31148#").as_deref(), Some("31148"));
        assert_eq!(text(b"Verizon\0\0\0").as_deref(), Some("Verizon"));
        assert_eq!(text(b"\0\0"), None);
        assert_eq!(digits(&[3, b'3', b'1', b'1', 0]).as_deref(), Some("311"));
        assert_eq!(digits(&[9, b'3']), None);
    }

    #[test]
    fn frame_offsets() {
        let p = attach_apn(1, "vzwinternet", PDP_IPV4V6);
        assert_eq!(p.len(), 0xfb - 12);
        assert_eq!((p[0], p[1], p[2]), (1, 14, 1));
        assert_eq!(&p[4..15], b"vzwinternet");
        assert_eq!((p[0xda - 12], p[0xf8 - 12]), (3, 3));

        assert_eq!(
            &ims_data_profile("ims", false)[0xea - 12..0xee - 12],
            &[0x40, 0, 0, 0]
        );
        assert_eq!(mobile_data_state(true, false), [1, 0]);
        assert_eq!(mobile_data_state(false, true), [0, 1]);
        let p = data_profile(0, "fast.t-mobile.com", 0x01, false);
        assert_eq!(p.len(), 0xf6 - 12);
        assert_eq!(&p[..4], &[0, 0, 0, 0]);
        assert_eq!(&p[4..21], b"fast.t-mobile.com");
        assert_eq!(&p[0xea - 12..0xee - 12], &[0x01, 0, 0, 0]);
        let v4 = pdn_ip_address(2, IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(&v4[..6], &[2, 2, 192, 0, 2, 1]);
        let v6 = pdn_ip_address(3, IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(&v6[..2], &[3, 1]);
        assert_eq!(&v6[6..22], &Ipv6Addr::LOCALHOST.octets());
        let p = ims_data_profile("VZWIMS", true);
        assert_eq!(p.len(), 0xf6 - 12);
        assert_eq!(&p[..4], &[2, 0, 0, 0]);
        assert_eq!(&p[4..10], b"VZWIMS");
        assert_eq!(&p[0xea - 12..0xee - 12], &[0x40, 1, 0, 0]);

        let p = carrier_config("/mnt/x", &[0xab; 20]);
        assert_eq!(p.len(), 520);
        assert_eq!(&p[..10], &[6, 0, 0, 0, b'/', b'm', b'n', b't', b'/', b'x']);
        assert_eq!(&p[260..265], &[20, 0, 0, 0, 0xab]);
        assert_eq!(p[284], 0);
    }

    #[test]
    fn setup_data_call_frame() {
        let p = setup_data_call(1, "VZWINTERNET", PDP_IPV4V6);
        assert_eq!(p.len(), 0x27e - 12);
        let f = |at: usize| p[at - 12];
        assert_eq!((f(0x0c), f(0x0d), f(0x0e), f(0x0f)), (1, 14, 1, 0));
        assert_eq!(&p[0x10 - 12..0x10 - 12 + 11], b"VZWINTERNET");
        assert_eq!((f(0xda), f(0xf5), f(0xf8)), (3, 1, 0));
        assert_eq!(&p[0xfc - 12..0x100 - 12], &[0xff; 4]);
        assert_eq!(f(0x100), 0);
        assert_eq!(&p[0x101 - 12..0x105 - 12], &[0xff; 4]);
        assert_eq!((f(0x105), f(0x106)), (1, 2));
        assert_eq!(&p[0x10a - 12..0x10a - 12 + 11], b"VZWINTERNET");
        assert_eq!((f(0xdb), deact_data_call(1)), (0, [1, 0]));

        let p = setup_ims_call(3, "ims", PDP_IPV4V6);
        let f = |at: usize| p[at - 12];
        assert_eq!((f(0x0c), f(0x0e), f(0x0f), f(0xda), f(0xdb)), (3, 1, 1, 3, 3));
        assert_eq!(&p[0x10a - 12..0x10a - 12 + 3], b"ims");
    }

    fn record(len: usize, cid: u8, active: bool) -> Vec<u8> {
        let mut r = vec![0u8; len];
        r[2] = cid;
        r[3] = active.into();
        r[4] = PDP_IPV4V6;
        r[5..9].copy_from_slice(&[100, 64, 1, 2]);
        r[9] = 0x26;
        r[10] = 0x07;
        r[24] = 0x01;
        r[0x1a..0x1e].copy_from_slice(&[198, 224, 166, 135]);
        r[0x2e..0x32].copy_from_slice(&[198, 224, 167, 135]);
        r[0x1e] = 0x20;
        r[0x1f] = 0x01;
        r[0x2d] = 0x53;
        r[0x7f..0x81].copy_from_slice(&1428u16.to_le_bytes());
        r
    }

    #[test]
    fn data_call_records() {
        let c = data_call(&record(0x124, 1, true)).unwrap();
        assert_eq!(
            (c.cid, c.active, c.pdp, c.mtu, c.fail_cause),
            (1, true, 3, 1428, 0)
        );
        assert_eq!(c.ipv4, Some(Ipv4Addr::new(100, 64, 1, 2)));
        assert_eq!(c.ipv6, Some("2607::1".parse().unwrap()));
        assert_eq!(
            c.dns4,
            [
                Ipv4Addr::new(198, 224, 166, 135),
                Ipv4Addr::new(198, 224, 167, 135)
            ]
        );
        assert_eq!(c.dns6, ["2001::53".parse::<Ipv6Addr>().unwrap()]);
        assert!(c.pcscf4.is_empty() && c.pcscf6.is_empty());
        let mut ims = record(0x124, 3, true);
        ims[0x47..0x4b].copy_from_slice(&[10, 0, 0, 5]);
        ims[0x5f] = 0xfd;
        ims[0x6e] = 0x06;
        let c = data_call(&ims).unwrap();
        assert_eq!(c.pcscf4, [Ipv4Addr::new(10, 0, 0, 5)]);
        assert_eq!(c.pcscf6, ["fd00::6".parse::<Ipv6Addr>().unwrap()]);
        assert_eq!(data_call(&[0; 0x80]), None);

        let mut failed = vec![0u8; 0x118];
        failed[..2].copy_from_slice(&0xffffu16.to_le_bytes());
        failed[2] = 1;
        let c = data_call(&failed).unwrap();
        assert_eq!(
            (c.active, c.fail_cause, c.ipv4, c.mtu),
            (false, 0xffff, None, 0)
        );
    }

    #[test]
    fn data_call_lists() {
        for len in [0x118, 0x124] {
            let mut list = vec![2];
            list.extend(record(len, 2, true));
            list.extend(record(len, 1, false));
            let c = find_data_call(&list, 1).unwrap();
            assert_eq!((c.cid, c.active), (1, false));
            assert!(find_data_call(&list, 2).unwrap().active);
            assert_eq!(find_data_call(&list, 3), None);
        }
        assert_eq!(find_data_call(&[0], 1), None);
        assert_eq!(find_data_call(&[], 1), None);
        assert_eq!(find_data_call(&[1, 0, 0, 1], 1), None);
    }

    #[test]
    fn carrier_states() {
        assert_eq!(carrier_status(&[0, 0, 0, 0, 2, 0]), CarrierStatus::Loading);
        assert_eq!(carrier_status(&[1, 0, 0, 0, 0]), CarrierStatus::Loaded);
        assert_eq!(carrier_status(&[0; 8]), CarrierStatus::Unchanged);
        assert_eq!(carrier_status(&[0, 3]), CarrierStatus::Other);
    }

    #[test]
    fn sim_status_records() {
        assert_eq!(
            sim_status(&[0, 0, 0]).unwrap(),
            SimStatus {
                card: 0,
                app: None,
                pin1_retries: 0
            }
        );
        let mut p = vec![1, 0, 1];
        let mut app = [0u8; 63];
        app[1] = APP_PIN;
        app[0x3b] = 3;
        p.extend_from_slice(&app);
        assert_eq!(
            sim_status(&p).unwrap(),
            SimStatus {
                card: 1,
                app: Some(APP_PIN),
                pin1_retries: 3
            }
        );
        assert_eq!(sim_status(&[1]), None);
    }

    #[test]
    fn apdus() {
        let p = apdu(1, 0xa4, 0x08, 0x04, 2, &[0x2f, 0xe2]);
        assert_eq!(p.len(), 0x1a + 4);
        assert_eq!(&p[..8], &[1, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&p[8..12], &[0xa4, 0, 0, 0]);
        assert_eq!(&p[24..28], &[2, 0, 0x2f, 0xe2]);
        assert_eq!(apdu(5, 0xb0, 0, 0, 0, &[])[4], 0x41);
        let (sw, data) = apdu_answer(&[0x90, 0x00, 2, 0, 0x98, 0x10]).unwrap();
        assert_eq!((sw, data), (0x9000, &[0x98, 0x10][..]));
        assert_eq!(apdu_answer(&[0x6c, 0x0a, 0, 0]).unwrap().0, 0x6c0a);
    }

    #[test]
    fn registration() {
        let mut ps = vec![0u8; 0x19];
        ps[0] = 1;
        ps[3] = 14;
        let r = reg_state(&ps, true).unwrap();
        assert_eq!((reg(r.state), technology(r.rat)), (Reg::Home, "4g"));
        assert_eq!(reg_state(&ps[..0x18], true), None);
        assert_eq!(technology(16), "2g");
        assert_eq!(technology(21), "5g");
        assert_eq!(reg(12), Reg::Searching);
    }

    #[test]
    fn signal_from_the_lte_block() {
        let mut p = vec![0u8; 0x60];
        // A live sample: 14 ASU, RSRP -115 dBm, RSRQ -12 dB.
        for (i, v) in [14u32, 115, 12, 20, 1, 6].iter().enumerate() {
            p[0x3e + 4 * i..0x42 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(lte_signal(&p), Some(26));
        p[0x42] = 0xff;
        assert_eq!(lte_signal(&p), None);
    }

    #[test]
    fn operator_fields() {
        let mut p = vec![0u8; 0x66];
        p[..6].copy_from_slice(b"311480");
        p[6..13].copy_from_slice(b"Verizon");
        let (plmn, short, long) = operator(&p).unwrap();
        assert_eq!(plmn.as_deref(), Some("311480"));
        assert_eq!(short.as_deref(), Some("Verizon"));
        assert_eq!(long, None);
    }

    #[test]
    fn sim_requests_are_device_specific() {
        assert_eq!(slot_map(false), [2, 0, 1, 0, 0]);
        assert_eq!(slot_map(true), [2, 1, 0, 0, 0]);
        let (cmd, normal) = open_usim_channel(false);
        assert_eq!(cmd, id::OPEN_SIM_CHANNEL_WITH_P2);
        assert_eq!(normal.len(), 18);
        assert_eq!(normal[17], 0);
        let (cmd, cpif) = open_usim_channel(true);
        assert_eq!(cmd, id::OPEN_SIM_CHANNEL);
        assert_eq!(cpif, normal[..17]);
    }

    #[test]
    fn open_channel_session() {
        // A live S5300 answer: channel 3, then SW1 SW2.
        assert_eq!(channel(&[0x03, 0, 0, 0, 0x90, 0x00]), Some(3));
        assert_eq!(channel(&[0x00, 0, 0, 0, 0x6a, 0x82]), Some(0));
        assert_eq!(channel(&[0x01, 0x00]), None);
    }
}
