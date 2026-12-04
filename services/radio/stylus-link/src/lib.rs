//! What stylus-link decides, apart from talking to BlueZ and sysfs: the
//! controller's frames, the stylus' notifications and what each one asks
//! for.
//!
//! The protocol follows the stock Android stack of the OnePlus Pad 4 as John
//! Stockdale's iceland-pen daemon (BSD-3-Clause) worked it out and proved it
//! on the tablet: the GATT characteristics, the order of the downlink
//! commands after the timing block, the pressure stream and the barrel
//! button codes.

/// The touch controller's attributes (the kernel's
/// `Documentation/ABI/testing/sysfs-driver-input-nt36536`).
pub const ATTR_UPLINK: &str = "pen_uplink";
pub const ATTR_DOWNLINK: &str = "pen_downlink";
pub const ATTR_INPUT: &str = "pen_input";

/// Takes the controller's timing block (written with response) and streams
/// the tip pressure back. A device with this characteristic is the stylus.
pub const UUID_TIMING: &str = "0783b03e-8535-b5a0-7140-a304d2495cbb";
/// The stylus' text console (Nordic UART TX).
pub const UUID_CONSOLE: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";
/// The barrel button: 02 pressed, anything else released.
pub const UUID_BUTTON: &str = "180938ac-2a69-11ec-8d3d-0242ac130003";
/// Every characteristic whose notifications stock turns on.
pub const NOTIFY_UUIDS: [&str; 7] = [
    UUID_TIMING,
    "18093046-2a69-11ec-8d3d-0242ac130003",
    UUID_BUTTON,
    "1809396a-2a69-11ec-8d3d-0242ac130003",
    "180932da-2a69-11ec-8d3d-0242ac130003",
    "180937bc-2a69-11ec-8d3d-0242ac130003",
    UUID_CONSOLE,
];

/// The downlink commands that follow the timing block, as stock sends them.
pub const AFTER_TIMING: [&str; 5] = [
    "cfg_id 1",
    "pen_info 2",
    "con_sta 1",
    "timing_ack 1",
    "hopfrq_ack 1",
];

/// What the stylus prints on its console when it wakes. It applies the
/// timing only while awake, so the handshake is sent again.
pub const WAKE_WORDS: [&str; 1] = ["sleep exit"];
/// What the stylus prints on its console when it goes to sleep.
pub const SLEEP_WORDS: [&str; 1] = ["sleep enter"];

/// The refresh rate, in mHz, an OPP stylus syncs with the panel at: at
/// another rate the controller does not sense it.
pub const STYLUS_MILLIHERTZ: u32 = 120_000;
/// Who holds the rate on Denial's control socket.
pub const HOLDER: &str = "stylus-link";

/// The barrel button's pressed code on `UUID_BUTTON`.
const BUTTON_PRESSED: u8 = 0x02;
/// The stylus' pressure frame on `UUID_TIMING`: this prefix, then the
/// pressure, little-endian.
const PRESSURE_PREFIX: [u8; 4] = [0xaa, 0x01, 0x01, 0x02];

/// The controller's last uplink frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uplink {
    /// Counts the frames since the driver started; 0 before the first.
    pub seq: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
}

impl Uplink {
    /// Parses `pen_uplink`: "<seq> <type> <len> <payload hex>".
    pub fn parse(text: &str) -> Option<Uplink> {
        let mut fields = text.split_whitespace();
        let seq = fields.next()?.parse().ok()?;
        let kind = fields.next()?.parse().ok()?;
        let len: usize = fields.next()?.parse().ok()?;
        let payload = match fields.next() {
            Some(hex) => decode_hex(hex)?,
            None => Vec::new(),
        };
        (payload.len() == len && fields.next().is_none()).then_some(Uplink { seq, kind, payload })
    }
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// The tip pressure in a notification of `UUID_TIMING`, if it is one.
pub fn pressure(data: &[u8]) -> Option<u16> {
    match data {
        [a, b, c, d, lo, hi, ..] if [*a, *b, *c, *d] == PRESSURE_PREFIX => {
            Some(u16::from_le_bytes([*lo, *hi]))
        }
        _ => None,
    }
}

pub fn is_wake(console: &str) -> bool {
    WAKE_WORDS.iter().any(|w| console.contains(w))
}

pub fn is_sleep(console: &str) -> bool {
    SLEEP_WORDS.iter().any(|w| console.contains(w))
}

/// Denial's control request (protocol 1) that holds the built-in panels at
/// `millihertz` without a modeset, or releases them for None.
pub fn hold_request(millihertz: Option<u32>) -> String {
    match millihertz {
        Some(rate) => format!(
            r#"{{"version":1,"id":1,"method":"refresh.hold","params":{{"holder":"{HOLDER}","millihertz":{rate}}}}}"#
        ),
        None => format!(
            r#"{{"version":1,"id":1,"method":"refresh.release","params":{{"holder":"{HOLDER}"}}}}"#
        ),
    }
}

/// The device object of a GATT characteristic,
/// `/org/bluez/hci0/dev_X/service0040/char0047` -> `/org/bluez/hci0/dev_X`.
pub fn device_of(characteristic: &str) -> Option<&str> {
    let (service, _) = characteristic.rsplit_once('/')?;
    let (device, _) = service.rsplit_once('/')?;
    device.contains("/dev_").then_some(device)
}

/// What the pen's notifications ask the controller for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A `pen_input` line.
    Inject(String),
    /// A `pen_downlink` line.
    Downlink(String),
}

/// The stylus state mirrored into the controller.
#[derive(Default, Debug)]
pub struct Mirror {
    pressure: Option<u16>,
    press: Option<bool>,
    button: bool,
}

impl Mirror {
    /// A pressure frame: the value goes to the pen input device on change,
    /// whether the tip is pressed to the controller on change.
    pub fn pressure(&mut self, value: u16) -> Vec<Action> {
        let mut out = Vec::new();
        if self.pressure != Some(value) {
            self.pressure = Some(value);
            out.push(Action::Inject(format!("pressure {value}")));
        }
        let press = value > 0;
        if self.press != Some(press) {
            self.press = Some(press);
            out.push(Action::Downlink(format!("press {}", u8::from(press))));
        }
        out
    }

    /// A barrel button notification. The stylus drops a release now and
    /// then (three quick presses arrived as 02 02 02 03) and sends other
    /// codes for a release (03 short, 04 long): a press while down is a
    /// release and a press, anything but a press is a release.
    pub fn button(&mut self, data: &[u8]) -> Vec<Action> {
        let mut out = Vec::new();
        if data == [BUTTON_PRESSED] {
            if self.button {
                out.push(Action::Inject("button 1 0".into()));
            }
            self.button = true;
            out.push(Action::Inject("button 1 1".into()));
        } else {
            self.button = false;
            out.push(Action::Inject("button 1 0".into()));
        }
        out
    }

    /// After a timing block the controller has forgotten the press state.
    pub fn timing_sent(&mut self) {
        self.press = None;
    }

    /// The link dropped: release what is held.
    pub fn reset(&mut self) -> Vec<Action> {
        let held = self.button;
        *self = Mirror::default();
        if held {
            vec![Action::Inject("button 1 0".into())]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uplink_parses() {
        assert_eq!(
            Uplink::parse("3 1 4 0a0bff00\n"),
            Some(Uplink {
                seq: 3,
                kind: 1,
                payload: vec![0x0a, 0x0b, 0xff, 0x00]
            })
        );
        assert_eq!(
            Uplink::parse("0 0 0\n"),
            Some(Uplink {
                seq: 0,
                kind: 0,
                payload: vec![]
            })
        );
        assert_eq!(Uplink::parse("3 1 5 0a0bff00\n"), None);
        assert_eq!(Uplink::parse("3 1 2 0g00\n"), None);
        assert_eq!(Uplink::parse(""), None);
    }

    #[test]
    fn pressure_frames() {
        assert_eq!(pressure(&[0xaa, 1, 1, 2, 0x34, 0x12]), Some(0x1234));
        assert_eq!(pressure(&[0xaa, 1, 1, 2, 0, 0, 9]), Some(0));
        assert_eq!(pressure(&[0xaa, 1, 1, 3, 0x34, 0x12]), None);
        assert_eq!(pressure(&[0xaa, 1, 1, 2, 0x34]), None);
    }

    #[test]
    fn pressure_mirrors_on_change() {
        let mut m = Mirror::default();
        assert_eq!(
            m.pressure(0),
            vec![
                Action::Inject("pressure 0".into()),
                Action::Downlink("press 0".into())
            ]
        );
        assert_eq!(m.pressure(0), vec![]);
        assert_eq!(
            m.pressure(800),
            vec![
                Action::Inject("pressure 800".into()),
                Action::Downlink("press 1".into())
            ]
        );
        assert_eq!(m.pressure(900), vec![Action::Inject("pressure 900".into())]);
        m.timing_sent();
        assert_eq!(m.pressure(900), vec![Action::Downlink("press 1".into())]);
    }

    #[test]
    fn button_codes() {
        let mut m = Mirror::default();
        assert_eq!(m.button(&[2]), vec![Action::Inject("button 1 1".into())]);
        assert_eq!(
            m.button(&[2]),
            vec![
                Action::Inject("button 1 0".into()),
                Action::Inject("button 1 1".into())
            ]
        );
        assert_eq!(m.button(&[4]), vec![Action::Inject("button 1 0".into())]);
        assert_eq!(m.reset(), vec![]);
        m.button(&[2]);
        assert_eq!(m.reset(), vec![Action::Inject("button 1 0".into())]);
    }

    #[test]
    fn characteristic_device() {
        assert_eq!(
            device_of("/org/bluez/hci0/dev_C0_87_06_07_FE_68/service0040/char0047"),
            Some("/org/bluez/hci0/dev_C0_87_06_07_FE_68")
        );
        assert_eq!(device_of("/org/bluez/hci0"), None);
    }

    #[test]
    fn wake() {
        assert!(is_wake("[I] sleep exit\r\n"));
        assert!(!is_wake("mcu set timing"));
        assert!(is_sleep("[I] sleep enter\r\n"));
        assert!(!is_sleep("[I] sleep exit\r\n"));
    }

    #[test]
    fn hold_requests() {
        assert_eq!(
            hold_request(Some(120_000)),
            r#"{"version":1,"id":1,"method":"refresh.hold","params":{"holder":"stylus-link","millihertz":120000}}"#
        );
        assert_eq!(
            hold_request(None),
            r#"{"version":1,"id":1,"method":"refresh.release","params":{"holder":"stylus-link"}}"#
        );
    }
}
