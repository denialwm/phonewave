//! The device file, the APN override and the user's settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::Deserialize;

use crate::data::{ENDPOINT_EMBEDDED, Endpoint};

pub const DEVICE_FILE: &str = "/etc/dmail/device.toml";
/// The device file a boot image carries in its tail, which the phone mounts
/// at the running kernel's modules folder.
const TAIL_DEVICE_FILE: &str = "dmail/device.toml";
pub const APN_FILE: &str = "/etc/dmail/apn.toml";
pub const STATE_DIR: &str = "/var/lib/dmail";
/// The folder in `STATE_DIR` with the person's messages, calls and MMS
/// parts: under the PIN's key where the phone encrypts its data, so closed
/// while the phone is locked (see `crate::locked`).
pub const STORE: &str = "store";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// QMI: the data path. Absent on a SIT modem.
    #[serde(default)]
    pub data: DataConfig,
    /// MediaTek / AT modem backend. When set, dmail uses AT over a char device
    /// and a pre-created raw-IP netdev (e.g. ccmni0) instead of QMI over QRTR.
    pub at: Option<AtConfig>,
    /// A Samsung Shannon modem, driven over SIT instead of QMI.
    pub sit: Option<SitConfig>,
    /// VoLTE: what the modem is told about the phone. None: no VoLTE.
    pub ims: Option<ImsConfig>,
    /// What modem-setup hands the modem before it starts.
    #[serde(default)]
    pub modem: ModemConfig,
}

/// What modem-setup hands the modem before it starts. See DESIGN.md, Boot.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModemConfig {
    /// Where the phone keeps the feature map its modem reads from SMEM.
    pub feature_map: Option<FeatureMap>,
}

/// A partition, by its label, and the byte offset of the record in it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FeatureMap {
    pub partition: String,
    pub offset: u64,
}

impl ModemConfig {
    /// The environment modem-setup reads this from.
    pub fn setup_env(&self) -> Vec<(&'static str, String)> {
        match &self.feature_map {
            Some(map) => vec![
                ("DMAIL_FEATURE_MAP_PARTITION", map.partition.clone()),
                ("DMAIL_FEATURE_MAP_OFFSET", map.offset.to_string()),
            ],
            None => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtConfig {
    /// Character device for AT commands, e.g. `/dev/ttyC0`.
    pub port: String,
    /// Raw-IP cellular network interface, e.g. `ccmni0`.
    pub interface: String,
    /// Optional sysfs directory whose `state` file reports `ready`.
    pub modem_sysfs: Option<String>,
}

/// The phone as its stock Android names it, from the build's properties.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImsConfig {
    pub manufacturer: String,
    pub model: String,
    pub build: String,
    pub release: String,
    pub sdk: String,
    /// The device's code name, such as `oriole`: SIT modems tell their IMS
    /// stack.
    #[serde(default)]
    pub device: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataConfig {
    pub ipa_netdev: String,
    pub dpm: Dpm,
    pub qmap: String,
    pub dl_datagrams: u32,
    pub dl_datagram_size: u32,
    pub mtu_max: u32,
}

/// The data port's framing: QMAPv5 on IPA v4.5 and later, QMAPv4 (QMAP
/// with the MAPv4 checksum header and trailer) before that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qmap {
    V4,
    V5,
}

impl DataConfig {
    pub fn qmap(&self) -> Option<Qmap> {
        match self.qmap.as_str() {
            "v4" => Some(Qmap::V4),
            "v5" => Some(Qmap::V5),
            _ => None,
        }
    }
}

/// A SIT modem: its port and what the CP needs before it registers. See
/// DESIGN.md, SIT.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitConfig {
    /// The WWAN port under /dev for logical SIM slot 0.
    pub port: String,
    /// The confpack as the CP sees it, over RFS.
    pub confpack: String,
    /// The confpack's carrier database as this side sees it.
    pub cfg_db: PathBuf,
    /// SET_NR_MODE: 1 keeps 5G to NSA.
    pub nr_mode: u8,
    /// SET_PREFERRED_NTW_TYPE, Android's network type numbers.
    pub preferred_network_type: u32,
    /// Extras by confpack entry name, such as `us_vzw`.
    #[serde(default)]
    pub carrier: BTreeMap<String, CarrierExtras>,
}

/// What a carrier needs beyond the defaults: sit/carriers.toml, which is
/// built in, explains each key.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CarrierExtras {
    pub ims_apn: Option<String>,
    pub ims_attach: Option<bool>,
    pub ims_user_agent: Option<String>,
    pub mms_apn: Option<String>,
    pub mmsc: Option<String>,
    pub mms_proxy: Option<String>,
    pub mms_append_transaction_id: Option<bool>,
    pub mms_notify_location: Option<bool>,
    pub mms_headers: Option<Vec<String>>,
}

/// The IMS APN that 459 of 518 carriers in stock's CarrierSettings use.
pub const IMS_APN: &str = "ims";

impl CarrierExtras {
    pub fn ims_apn(&self) -> &str {
        self.ims_apn.as_deref().unwrap_or(IMS_APN)
    }

    pub fn ims_attach(&self) -> bool {
        self.ims_attach.unwrap_or(false)
    }

    /// `over`'s keys where it has them, else these.
    fn merged(&self, over: &CarrierExtras) -> CarrierExtras {
        CarrierExtras {
            ims_apn: over.ims_apn.clone().or_else(|| self.ims_apn.clone()),
            ims_attach: over.ims_attach.or(self.ims_attach),
            ims_user_agent: over
                .ims_user_agent
                .clone()
                .or_else(|| self.ims_user_agent.clone()),
            mms_apn: over.mms_apn.clone().or_else(|| self.mms_apn.clone()),
            mmsc: over.mmsc.clone().or_else(|| self.mmsc.clone()),
            mms_proxy: over.mms_proxy.clone().or_else(|| self.mms_proxy.clone()),
            mms_append_transaction_id: over
                .mms_append_transaction_id
                .or(self.mms_append_transaction_id),
            mms_notify_location: over.mms_notify_location.or(self.mms_notify_location),
            mms_headers: over
                .mms_headers
                .clone()
                .or_else(|| self.mms_headers.clone()),
        }
    }
}

const BUILT_IN_CARRIERS: &str = include_str!("sit/carriers.toml");

impl SitConfig {
    /// The extras for a confpack entry: the built-in table's, with the
    /// device file's on top. The defaults for an entry neither names.
    pub fn extras(&self, entry: Option<&str>) -> CarrierExtras {
        let Some(entry) = entry else {
            return CarrierExtras::default();
        };
        let built_in: BTreeMap<String, CarrierExtras> =
            toml::from_str(BUILT_IN_CARRIERS).expect("sit/carriers.toml");
        let base = built_in.get(entry).cloned().unwrap_or_default();
        match self.carrier.get(entry) {
            Some(over) => base.merged(over),
            None => base,
        }
    }
}

/// The hardware data port, as `qmicli --dpm-open-port` names its parts.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dpm {
    pub ep_type: String,
    pub iface: u32,
    pub rx: u32,
    pub tx: u32,
}

/// The device file: /etc's, which overrides, else the one the boot image's
/// tail carries. None: this phone's modem is not set up.
pub fn device_file() -> Option<PathBuf> {
    let etc = PathBuf::from(DEVICE_FILE);
    if etc.exists() {
        return Some(etc);
    }
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    let tail = Path::new("/usr/lib/modules")
        .join(release.trim())
        .join(TAIL_DEVICE_FILE);
    tail.exists().then_some(tail)
}

impl Device {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let device: Device =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if device.at.is_some() && device.sit.is_some() {
            return Err(format!(
                "{}: [at] and [sit] are two kinds of modem: name one",
                path.display()
            ));
        }
        if let Some(at) = &device.at {
            if at.port.is_empty() || at.interface.is_empty() {
                return Err(format!(
                    "{}: [at] requires non-empty port and interface",
                    path.display()
                ));
            }
            return Ok(device);
        }
        if device.sit.is_some() {
            if !device.data.ipa_netdev.is_empty() {
                return Err(format!(
                    "{}: [sit] and [data] are two kinds of modem: name one",
                    path.display()
                ));
            }
            return Ok(device);
        }
        if let Some(map) = &device.modem.feature_map {
            if map.partition.is_empty() || map.partition.contains('/') {
                return Err(format!(
                    "{}: [modem.feature_map] partition must be a partition label",
                    path.display()
                ));
            }
        }
        device.endpoint()?;
        if device.data.qmap().is_none() {
            return Err(format!("{}: qmap is \"v4\" or \"v5\"", path.display()));
        }
        Ok(device)
    }

    pub fn endpoint(&self) -> Result<Endpoint, String> {
        let kind = match self.data.dpm.ep_type.as_str() {
            "embedded" => ENDPOINT_EMBEDDED,
            other => return Err(format!("unknown data endpoint type {other:?}")),
        };
        Ok(Endpoint {
            kind,
            iface: self.data.dpm.iface,
        })
    }
}

/// `apn = "name"` in the APN file, if there is one.
pub fn apn_override(path: &Path) -> Result<Option<String>, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Apn {
        apn: String,
    }
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Apn>(&text)
            .map(|a| Some(a.apn))
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub const DATA_ENABLED: &str = "data-enabled";
pub const RADIO_ENABLED: &str = "radio-enabled";
pub const DELIVERY_REPORTS: &str = "delivery-reports";
pub const SIM_SLOT: &str = "sim-slot";
pub const SIM_OFF: &str = "sim-off";
pub const CALL_SLOT: &str = "call-slot";
pub const MESSAGE_SLOT: &str = "message-slot";
pub const WIFI_LOCATION: &str = "wifi-location";
pub const PREFERRED_MODE: &str = "preferred-mode";
/// The SIM slots a phone can have, 1-based.
pub const SIM_SLOTS: std::ops::RangeInclusive<u8> = 1..=2;

/// What the user chose. Each setting is a number in a file of its own in the
/// state directory; a missing or unreadable file means the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Mobile data: on by default, as on any phone.
    pub data_enabled: bool,
    /// Cellular radio: on by default; off in airplane mode.
    pub radio_enabled: bool,
    /// Off by default: every report is an SMS from the network.
    pub delivery_reports: bool,
    /// The slot of the main SIM, which carries mobile data.
    pub sim_slot: u8,
    /// The slot whose SIM is not used; 0 for none.
    pub sim_off: u8,
    /// The slots calls and new conversations go out on; 0 for the main SIM.
    pub call_slot: u8,
    pub message_slot: u8,
    /// Off by default: on, GeoClue sends the access points around the phone
    /// to an online service.
    pub wifi_location: bool,
    /// Preferred RAT mode: 0 = 5g (auto), 1 = 4g, 2 = 4g-only.
    pub preferred_mode: u8,
}

impl Settings {
    pub fn load(dir: &Path) -> Self {
        let read = |name: &str| {
            fs::read_to_string(dir.join(name))
                .ok()
                .and_then(|s| s.trim().parse::<u8>().ok())
        };
        let slot = |name: &str| read(name).filter(|s| SIM_SLOTS.contains(s));
        Self {
            data_enabled: read(DATA_ENABLED) != Some(0),
            radio_enabled: read(RADIO_ENABLED) != Some(0),
            delivery_reports: read(DELIVERY_REPORTS) == Some(1),
            sim_slot: slot(SIM_SLOT).unwrap_or(1),
            sim_off: slot(SIM_OFF).unwrap_or(0),
            call_slot: slot(CALL_SLOT).unwrap_or(0),
            message_slot: slot(MESSAGE_SLOT).unwrap_or(0),
            wifi_location: read(WIFI_LOCATION) == Some(1),
            preferred_mode: read(PREFERRED_MODE).filter(|&m| m <= 2).unwrap_or(0),
        }
    }
}

/// Saves one setting, replacing its file whole.
pub fn save(dir: &Path, name: &str, value: u8) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.new"));
    fs::write(&tmp, format!("{value}\n"))?;
    fs::rename(tmp, dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_design_example() {
        let text = r#"
[data]
ipa_netdev = "rmnet_ipa0"
dpm = { ep_type = "embedded", iface = 1, rx = 2, tx = 24 }
qmap = "v5"
dl_datagrams = 16
dl_datagram_size = 8192
mtu_max = 1492
"#;
        let device: Device = toml::from_str(text).unwrap();
        assert_eq!(device.data.dpm.tx, 24);
        assert_eq!(device.endpoint().unwrap().kind, ENDPOINT_EMBEDDED);
    }

    #[test]
    fn qmap_versions() {
        let data = |qmap: &str| DataConfig {
            qmap: qmap.into(),
            ..DataConfig::default()
        };
        assert_eq!(data("v4").qmap(), Some(Qmap::V4));
        assert_eq!(data("v5").qmap(), Some(Qmap::V5));
        assert_eq!(data("v3").qmap(), None);
        assert_eq!(data("").qmap(), None);
        // Each version its own checksum offload, both with deaggregation.
        let v4 = crate::netlink::rmnet_flags(Qmap::V4);
        let v5 = crate::netlink::rmnet_flags(Qmap::V5);
        assert_eq!(v4, 0b0000_1101);
        assert_eq!(v5, 0b0011_0001);
    }

    #[test]
    fn reads_the_feature_map() {
        let text = r#"
[data]
ipa_netdev = "rmnet_ipa0"
dpm = { ep_type = "embedded", iface = 1, rx = 2, tx = 24 }
qmap = "v5"
dl_datagrams = 16
dl_datagram_size = 8192
mtu_max = 1492

[modem]
feature_map = { partition = "oplusreserve1", offset = 0x493000 }
"#;
        let path = std::env::temp_dir().join(format!("dmail-fmap-{}.toml", std::process::id()));
        fs::write(&path, text).unwrap();
        let device = Device::load(&path).unwrap();
        assert_eq!(
            device.modem.setup_env(),
            vec![
                ("DMAIL_FEATURE_MAP_PARTITION", "oplusreserve1".to_string()),
                ("DMAIL_FEATURE_MAP_OFFSET", "4796416".to_string()),
            ]
        );
        fs::write(&path, text.replace("oplusreserve1", "../sda")).unwrap();
        assert!(Device::load(&path).is_err());
        fs::remove_file(&path).unwrap();
        let device: Device = toml::from_str("").unwrap();
        assert!(device.modem.setup_env().is_empty());
    }

    #[test]
    fn reads_a_sit_device() {
        let text = r#"
[sit]
port = "wwan0sit0"
confpack = "/mnt/vendor/modem_img/images/default/confpack"
cfg_db = "/run/stock-firmware/modem/images/default/confpack/cfg.db"
nr_mode = 1
preferred_network_type = 9

[sit.carrier.us_vzw]
ims_apn = "VZWIMS"
"#;
        let path = std::env::temp_dir().join(format!("dmail-sit-{}.toml", std::process::id()));
        fs::write(&path, text).unwrap();
        let device = Device::load(&path).unwrap();
        let sit = device.sit.unwrap();
        assert_eq!(sit.preferred_network_type, 9);
        assert_eq!(sit.carrier["us_vzw"].ims_apn.as_deref(), Some("VZWIMS"));
        assert!(sit.extras(Some("us_vzw")).ims_attach());
        fs::write(&path, format!("{text}\n[data]\nipa_netdev = \"x\"\n")).unwrap();
        assert!(Device::load(&path).is_err());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn carrier_extras() {
        let mut sit = SitConfig::default();
        let vzw = sit.extras(Some("us_vzw"));
        assert_eq!((vzw.ims_apn(), vzw.ims_attach()), ("VZWIMS", true));
        assert_eq!(
            vzw.ims_user_agent.as_deref(),
            Some("#MANUFACTURE#---#MODEL#---#BUILD#")
        );
        let tmo = sit.extras(Some("us_tmo"));
        assert_eq!((tmo.ims_apn(), tmo.ims_attach()), ("ims", false));
        assert_eq!(sit.extras(Some("us_att")), CarrierExtras::default());
        assert_eq!(sit.extras(None).ims_apn(), "ims");
        sit.carrier.insert(
            "us_vzw".into(),
            CarrierExtras {
                ims_apn: Some("IMS".into()),
                ..Default::default()
            },
        );
        let vzw = sit.extras(Some("us_vzw"));
        assert_eq!((vzw.ims_apn(), vzw.ims_attach()), ("IMS", true));
    }

    #[test]
    fn settings_default_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("dmail-settings-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let defaults = Settings {
            data_enabled: true,
            radio_enabled: true,
            delivery_reports: false,
            sim_slot: 1,
            sim_off: 0,
            call_slot: 0,
            message_slot: 0,
            wifi_location: false,
            preferred_mode: 0,
        };
        assert_eq!(Settings::load(&dir), defaults);
        save(&dir, DATA_ENABLED, 0).unwrap();
        save(&dir, RADIO_ENABLED, 0).unwrap();
        save(&dir, DELIVERY_REPORTS, 1).unwrap();
        save(&dir, SIM_SLOT, 2).unwrap();
        save(&dir, SIM_OFF, 1).unwrap();
        save(&dir, CALL_SLOT, 2).unwrap();
        save(&dir, MESSAGE_SLOT, 1).unwrap();
        save(&dir, WIFI_LOCATION, 1).unwrap();
        let saved = Settings::load(&dir);
        assert_eq!(
            (
                saved.data_enabled,
                saved.radio_enabled,
                saved.delivery_reports,
                saved.sim_slot,
                saved.wifi_location
            ),
            (false, false, true, 2, true)
        );
        assert_eq!(
            (saved.sim_off, saved.call_slot, saved.message_slot),
            (1, 2, 1)
        );
        save(&dir, SIM_SLOT, 9).unwrap();
        assert_eq!(Settings::load(&dir).sim_slot, 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
