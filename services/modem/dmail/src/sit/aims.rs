//! The messages for AIMS, the CP's own IMS stack. Layouts are facts from the
//! stock ShannonIms app (`RilReq*.getBytes()` and the `RilInd*` parsers,
//! little endian), found and checked live for the ModemManager Shannon
//! plugin (pixel6-mainline-nura). See DESIGN.md, SIT, step 8.

use super::msg::DataCall;

/// AIMS_STACK_START and AIMS_STACK_STOP: SIM ready, stack 1.
pub const STACK: [u8; 2] = [1, 1];
/// AIMS_DEL_PDN_INFO: cellular, the IMS PDN, reason 0.
pub const DEL_PDN: [u8; 3] = [1, 2, 0];
/// SET_VOICE_OPERATION: u32 1, as ShannonIms sends before registering.
pub const VOICE_OPERATION: [u8; 4] = [1, 0, 0, 0];

/// What the CP's IMS stack is told about the phone, as its stock Android
/// names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub manufacturer: String,
    pub model: String,
    pub build: String,
    pub device: String,
    /// The Android release, such as `16`.
    pub release: String,
    /// The SIP User-Agent.
    pub user_agent: String,
}

/// The most common form among stock's per-carrier user agents; for carriers
/// that name none.
pub const DEFAULT_USER_AGENT: &str = "#MANUFACTURE# #MODEL# #BUILD#";

/// Fills a user agent template the way ShannonIms does.
pub fn user_agent(template: &str, id: &Identity) -> String {
    template
        .replace("#MANUFACTURE#", &id.manufacturer)
        .replace("#MODEL#", &id.model)
        .replace("#BUILD#", &id.build)
        .replace("#AV#", &id.release)
}

fn le16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn le32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// AIMS_HIDDEN_MENU: u8 more parts follow, u16 length, the part.
fn hidden_menu(more: bool, part: &[u8]) -> Vec<u8> {
    let mut out = vec![more.into()];
    le16(&mut out, part.len() as u16);
    out.extend_from_slice(part);
    out
}

/// The first part (RegistrationAdaptor.sendHiddenMenu): TLVs, a u16 tag then
/// an i32, or a u16 tag then text ended by `##`. Timers 523..533 at 30 s,
/// the phone's identity (772..776) and user agent (519), then fixed flags.
/// Without it the stack fails to register at once (status 5).
pub fn hidden_menu_identity(id: &Identity) -> Vec<u8> {
    let mut d = Vec::new();
    let int = |d: &mut Vec<u8>, tag: u16, v: u32| {
        le16(d, tag);
        le32(d, v);
    };
    let text = |d: &mut Vec<u8>, tag: u16, v: &str| {
        le16(d, tag);
        d.extend_from_slice(v.as_bytes());
        d.extend_from_slice(b"##");
    };
    for tag in [523, 527, 529, 531, 533] {
        int(&mut d, tag, 30);
    }
    text(&mut d, 772, &id.manufacturer);
    text(&mut d, 773, &id.model);
    text(&mut d, 774, &id.build);
    text(&mut d, 775, &id.device);
    text(&mut d, 776, &id.release);
    text(&mut d, 519, &id.user_agent);
    int(&mut d, 1044, 1);
    int(&mut d, 1045, 1);
    for tag in [1080, 1081, 1082, 1084] {
        int(&mut d, tag, 0);
    }
    hidden_menu(true, &d)
}

/// The last part: the media configuration. `03 03`, no video formats, the
/// AS/RS/RR bandwidths and video orientation all 0: voice only.
pub fn hidden_menu_media() -> Vec<u8> {
    let mut d = vec![3, 3, 0];
    d.resize(3 + 12 + 3, 0);
    hidden_menu(false, &d)
}

/// AIMS_ADD_PDN_INFO (RilReqAddPdnInfo.getBytes()): the IMS PDN's addresses,
/// P-CSCFs and DNS servers for the stack, cellular, nothing else offered.
pub fn add_pdn_info(call: &DataCall) -> Vec<u8> {
    let ip_type = match (call.ipv4.is_some(), call.ipv6.is_some()) {
        (true, true) => 3,
        (false, true) => 2,
        _ => 1,
    };
    let mut b = vec![2, ip_type];
    b.extend_from_slice(&call.ipv4.map_or([0; 4], |a| a.octets()));
    b.extend_from_slice(&call.ipv6.map_or([0; 16], |a| a.octets()));
    // HD internet, operator, registration style, a new PDN, no autoconfig.
    b.extend_from_slice(&[17, 0, 0, 1, 0, 0]);
    // Offering type (feature tags).
    le16(&mut b, 0x23);
    // Registration type, init type, network type cellular.
    b.extend_from_slice(&[0, 0, 1]);
    // Wi-Fi MAC.
    b.extend_from_slice(&[0; 6]);
    let v4 = &call.pcscf4[..call.pcscf4.len().min(3)];
    b.push(v4.len() as u8);
    v4.iter().for_each(|a| b.extend_from_slice(&a.octets()));
    let v6 = &call.pcscf6[..call.pcscf6.len().min(3)];
    b.push(v6.len() as u8);
    v6.iter().for_each(|a| b.extend_from_slice(&a.octets()));
    for i in 0..2 {
        b.extend_from_slice(&call.dns4.get(i).map_or([0; 4], |a| a.octets()));
        b.extend_from_slice(&call.dns6.get(i).map_or([0; 16], |a| a.octets()));
    }
    // Wi-Fi-only access network and timestamps; the emergency registration
    // timer; Wi-Fi-only MCC/MNC, country and MTU; the RCS, vendor and
    // extended RCS masks; the VoWiFi E911 AID.
    b.extend_from_slice(&[0; 23]);
    le32(&mut b, 0);
    b.extend_from_slice(&[0; 10]);
    le32(&mut b, 0);
    le16(&mut b, 0);
    le32(&mut b, 0);
    b.extend_from_slice(&[0; 1 + 32]);
    // SIP delegate capability: one TLV, u16 1, u16 8, u64 0.
    le16(&mut b, 12);
    b.extend_from_slice(&[1, 0, 8, 0]);
    b.extend_from_slice(&[0; 8]);
    b
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegState {
    NotRegistered,
    Registered,
    /// Registered for emergency or limited service only.
    Limited,
    Other(u8),
}

/// IND_AIMS_REGISTRATION (RilIndRegistration): u8 state, u8 feature, u32
/// feature bitmask, u16 status, u16 URI length, u16 reason length, the URIs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub state: RegState,
    pub feature: u8,
    pub status: u16,
    pub uris: Option<String>,
}

pub fn registration(p: &[u8]) -> Option<Registration> {
    if p.len() < 8 {
        return None;
    }
    let state = match p[0] {
        1 => RegState::NotRegistered,
        2 => RegState::Registered,
        3 => RegState::Limited,
        n => RegState::Other(n),
    };
    let uri_len = p
        .get(8..10)
        .map_or(0, |b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let uris = p
        .get(12..12 + uri_len)
        .filter(|u| !u.is_empty())
        .map(|u| String::from_utf8_lossy(u).into_owned());
    Some(Registration {
        state,
        feature: p[1],
        status: u16::from_le_bytes([p[6], p[7]]),
        uris,
    })
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    fn id() -> Identity {
        Identity {
            manufacturer: "Google".into(),
            model: "Pixel 6".into(),
            build: "CP1A.260405.005".into(),
            device: "oriole".into(),
            release: "16".into(),
            user_agent: String::new(),
        }
    }

    #[test]
    fn user_agents() {
        assert_eq!(
            user_agent("#MANUFACTURE#---#MODEL#---#BUILD#", &id()),
            "Google---Pixel 6---CP1A.260405.005"
        );
        assert_eq!(
            user_agent(
                "T-Mobile EPSFB-ePDG-IR94-RTT-ussd #MANUFACTURE#/#MODEL# #BUILD#",
                &id()
            ),
            "T-Mobile EPSFB-ePDG-IR94-RTT-ussd Google/Pixel 6 CP1A.260405.005"
        );
        assert_eq!(
            user_agent(DEFAULT_USER_AGENT, &id()),
            "Google Pixel 6 CP1A.260405.005"
        );
    }

    #[test]
    fn hidden_menus() {
        let mut ident = id();
        ident.user_agent = "UA".into();
        let p = hidden_menu_identity(&ident);
        assert_eq!(p[0], 1);
        let len = usize::from(u16::from_le_bytes([p[1], p[2]]));
        assert_eq!(p.len(), 3 + len);
        // The first timer: tag 523, 30.
        assert_eq!(&p[3..9], &[0x0b, 0x02, 30, 0, 0, 0]);
        // Manufacturer follows the five timers.
        assert_eq!(&p[3 + 30..3 + 30 + 10], b"\x04\x03Google##");
        let ua = [&[0x07u8, 0x02][..], b"UA##"].concat();
        assert!(p.windows(ua.len()).any(|w| w == ua));
        assert_eq!(&p[p.len() - 6..], &[0x3c, 0x04, 0, 0, 0, 0]);

        let m = hidden_menu_media();
        assert_eq!(&m[..6], &[0, 18, 0, 3, 3, 0]);
        assert_eq!(m.len(), 21);
    }

    #[test]
    fn add_pdn_layout() {
        let call = DataCall {
            ipv6: Some("2600::1".parse().unwrap()),
            dns6: vec!["2001:4888::53".parse().unwrap()],
            pcscf6: vec![
                "2001:4888::5".parse().unwrap(),
                "2001:4888::6".parse().unwrap(),
            ],
            ..Default::default()
        };
        let b = add_pdn_info(&call);
        assert_eq!(&b[..2], &[2, 2]);
        assert_eq!(&b[2..6], &[0; 4]);
        assert_eq!(b[6..22], "2600::1".parse::<Ipv6Addr>().unwrap().octets());
        assert_eq!(&b[22..28], &[17, 0, 0, 1, 0, 0]);
        assert_eq!(&b[28..33], &[0x23, 0, 0, 0, 1]);
        // P-CSCFs after the MAC: none v4, two v6.
        assert_eq!((b[39], b[40]), (0, 2));
        assert_eq!(
            b[41..57],
            "2001:4888::5".parse::<Ipv6Addr>().unwrap().octets()
        );
        // DNS: v4 empty, then the v6 server.
        let dns = 41 + 32;
        assert_eq!(&b[dns..dns + 4], &[0; 4]);
        assert_eq!(
            b[dns + 4..dns + 20],
            "2001:4888::53".parse::<Ipv6Addr>().unwrap().octets()
        );
        assert_eq!(&b[b.len() - 14..b.len() - 10], &[12, 0, 1, 0]);
        // The plugin's frame for one v6 address and three P-CSCFs was 223 B.
        assert_eq!(b.len(), 223 - 16);

        let both = DataCall {
            ipv4: Some(Ipv4Addr::new(10, 0, 0, 1)),
            ..call
        };
        assert_eq!(add_pdn_info(&both)[1], 3);
    }

    #[test]
    fn registrations() {
        let mut p = vec![2, 1, 0, 0, 0, 0, 0, 0];
        let uris = b"<sip:+15550000@ims.example>";
        p.extend_from_slice(&(uris.len() as u16).to_le_bytes());
        p.extend_from_slice(&[0, 0]);
        p.extend_from_slice(uris);
        let r = registration(&p).unwrap();
        assert_eq!((r.state, r.feature, r.status), (RegState::Registered, 1, 0));
        assert_eq!(r.uris.as_deref(), Some("<sip:+15550000@ims.example>"));

        let r = registration(&[1, 0, 0, 0, 0, 0, 5, 0]).unwrap();
        assert_eq!(
            (r.state, r.status, r.uris),
            (RegState::NotRegistered, 5, None)
        );
        assert_eq!(registration(&[2, 0]), None);
    }
}
