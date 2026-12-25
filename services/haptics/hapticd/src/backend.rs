use crate::{Config, DeviceConfig, DeviceInfo, Waveform, parse_effects};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

pub trait Backend: Send {
    fn play(&mut self, duration_ms: u32, intensity: f64) -> io::Result<()>;
    /// Plays a waveform the actuator stores, once, to its own end.
    fn play_waveform(&mut self, _index: u16, _intensity: f64) -> io::Result<()> {
        Err(io::Error::other("this backend plays no stored waveforms"))
    }
    fn stop(&mut self) -> io::Result<()>;
}

pub struct Device {
    pub info: DeviceInfo,
    pub backend: Box<dyn Backend>,
    /// The canonical path the device was opened at.
    pub node: PathBuf,
    /// Found through udev tagging rather than configured, so it follows hotplug.
    pub tagged: bool,
    /// The named effects it stores.
    pub effects: BTreeMap<String, Waveform>,
    /// Minimum duration in ms for nonzero steps.
    pub min_duration_ms: u32,
    /// Minimum nonzero intensity (0..=1) for ERM stiction compensation.
    pub min_intensity: f64,
}

/// A force-feedback input tagged for hapticd, as udev describes it.
pub struct Tagged {
    pub id: String,
    pub node: PathBuf,
}

pub fn discover(config: &Config) -> io::Result<BTreeMap<String, Device>> {
    let mut devices = BTreeMap::new();
    let mut paths = Vec::new();
    for entry in &config.devices {
        if entry.id.is_empty() || devices.contains_key(&entry.id) {
            return Err(io::Error::other(
                "configured device IDs must be nonempty and unique",
            ));
        }
        let canonical = fs::canonicalize(&entry.path)?;
        if paths.contains(&canonical) {
            return Err(io::Error::other("device configured more than once"));
        }
        let mut device = open(entry)?;
        device.node = canonical.clone();
        paths.push(canonical);
        devices.insert(entry.id.clone(), device);
    }
    // Opt-in tagging avoids selecting gamepads, steering wheels or touchpads
    // merely because they expose force feedback.
    let mut enumerator = udev::Enumerator::new()?;
    enumerator.match_subsystem("input")?;
    enumerator.match_property("HAPTICD_DEVICE", "1")?;
    for entry in enumerator.scan_devices()? {
        let Some(found) = tagged(&entry) else {
            continue;
        };
        if paths.contains(&fs::canonicalize(&found.node)?) || devices.contains_key(&found.id) {
            continue;
        }
        match open_tagged(
            &found,
            config.effects.get(&found.id),
            config.min_duration_ms.get(&found.id).copied().unwrap_or(0),
            config.min_intensity.get(&found.id).copied().unwrap_or(0.0),
        ) {
            Ok(device) => {
                devices.insert(found.id, device);
            }
            Err(error) => eprintln!("hapticd: {}: {error}", found.id),
        }
    }
    Ok(devices)
}

/// The force-feedback input tagged for hapticd that `entry` is, if any.
pub fn tagged(entry: &udev::Device) -> Option<Tagged> {
    let property = |name| {
        entry
            .property_value(name)
            .and_then(|v| v.to_str())
            .map(str::to_owned)
    };
    if property("HAPTICD_DEVICE").as_deref() != Some("1")
        || !entry.sysname().as_encoded_bytes().starts_with(b"event")
    {
        return None;
    }
    Some(Tagged {
        id: property("HAPTICD_ID").unwrap_or_else(|| "builtin".into()),
        node: entry.devnode()?.to_path_buf(),
    })
}

pub fn open_tagged(
    found: &Tagged,
    effects: Option<&String>,
    min_duration_ms: u32,
    min_intensity: f64,
) -> io::Result<Device> {
    let mut device = open(&DeviceConfig {
        id: found.id.clone(),
        backend: "evdev".into(),
        path: found.node.clone(),
        gain: None,
        gain_max: None,
        effects: effects.cloned(),
        min_duration_ms,
        min_intensity,
    })?;
    device.tagged = true;
    Ok(device)
}

fn open(config: &DeviceConfig) -> io::Result<Device> {
    if !config.min_intensity.is_finite() || !(0.0..=1.0).contains(&config.min_intensity) {
        return Err(io::Error::other(
            "min_intensity must be finite, within 0..=1",
        ));
    }
    let effects =
        parse_effects(config.effects.as_deref().unwrap_or("")).map_err(io::Error::other)?;
    let (backend, intensity): (Box<dyn Backend>, bool) = match config.backend.as_str() {
        "evdev" => {
            let backend = Evdev::open(&config.path)?;
            if !effects.is_empty() && !backend.custom {
                return Err(io::Error::other(
                    "effects require FF_PERIODIC with FF_CUSTOM",
                ));
            }
            (Box::new(backend), true)
        }
        "sysfs" if !effects.is_empty() => {
            return Err(io::Error::other("sysfs devices store no effects"));
        }
        "sysfs" => {
            let backend = Sysfs::open(config)?;
            let intensity = backend.gain.is_some();
            (Box::new(backend), intensity)
        }
        _ => return Err(io::Error::other("backend must be evdev or sysfs")),
    };
    Ok(Device {
        info: DeviceInfo {
            id: config.id.clone(),
            name: config.id.clone(),
            backend: config.backend.clone(),
            intensity,
        },
        backend,
        node: config.path.clone(),
        tagged: false,
        effects,
        min_duration_ms: config.min_duration_ms,
        min_intensity: config.min_intensity,
    })
}

struct Sysfs {
    path: PathBuf,
    gain: Option<(String, u32)>,
}

impl Sysfs {
    fn open(config: &DeviceConfig) -> io::Result<Self> {
        for attribute in ["duration", "activate"] {
            OpenOptions::new()
                .write(true)
                .open(config.path.join(attribute))?;
        }
        let gain = match (&config.gain, config.gain_max) {
            (None, None) => None,
            (Some(name), Some(max))
                if max > 0
                    && !name.is_empty()
                    && Path::new(name).components().count() == 1
                    && !name.contains(['/', '.']) =>
            {
                OpenOptions::new()
                    .write(true)
                    .open(config.path.join(name))?;
                Some((name.clone(), max))
            }
            _ => {
                return Err(io::Error::other(
                    "gain requires a simple attribute name and positive gain_max",
                ));
            }
        };
        Ok(Self {
            path: config.path.clone(),
            gain,
        })
    }
}

impl Backend for Sysfs {
    fn play(&mut self, duration_ms: u32, intensity: f64) -> io::Result<()> {
        // Stop before setting gain: some drivers restore their gain on stop.
        self.stop()?;
        if intensity == 0.0 {
            return Ok(());
        }
        if let Some((name, max)) = &self.gain {
            let value = (intensity * f64::from(*max)).round() as u32;
            fs::write(self.path.join(name), format!("{value}\n"))?;
        }
        fs::write(self.path.join("duration"), format!("{duration_ms}\n"))?;
        fs::write(self.path.join("activate"), "1\n")
    }
    fn stop(&mut self) -> io::Result<()> {
        fs::write(self.path.join("activate"), "0\n")
    }
}

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_PERIODIC: u16 = 0x51;
const FF_CUSTOM: u16 = 0x5d;
nix::ioctl_read_buf!(ff_capabilities, b'E', 0x20 + EV_FF as u8, u8);
nix::ioctl_write_ptr!(upload_effect, b'E', 0x80, libc::ff_effect);
nix::ioctl_write_int!(remove_effect, b'E', 0x81);

struct Evdev {
    file: File,
    /// The rumble's slot; the kernel never turns an effect into another type.
    effect_id: i16,
    /// The stored waveforms' slot, an FF_CUSTOM periodic effect.
    waveform_id: i16,
    /// The slot last started, which `stop` stops.
    playing: i16,
    custom: bool,
}

impl Evdev {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut bits = [0u8; 16];
        // SAFETY: the ioctl writes only into the supplied capabilities buffer.
        unsafe { ff_capabilities(file.as_raw_fd(), &mut bits) }.map_err(io::Error::from)?;
        let has = |bit: u16| bits[usize::from(bit) / 8] & (1 << (bit % 8)) != 0;
        if !has(FF_RUMBLE) {
            return Err(io::Error::other("device does not support FF_RUMBLE"));
        }
        Ok(Self {
            file,
            effect_id: -1,
            waveform_id: -1,
            playing: -1,
            custom: has(FF_PERIODIC) && has(FF_CUSTOM),
        })
    }
    fn event(&mut self, id: i16, value: i32) -> io::Result<()> {
        // SAFETY: all-zero input_event is valid, including timeval.
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        event.type_ = EV_FF;
        event.code = id as u16;
        event.value = value;
        // SAFETY: initialized C structure, read for exactly its size.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&event as *const libc::input_event).cast::<u8>(),
                std::mem::size_of_val(&event),
            )
        };
        self.file.write_all(bytes)
    }
}

impl Backend for Evdev {
    fn play(&mut self, duration_ms: u32, intensity: f64) -> io::Result<()> {
        self.stop()?;
        if intensity == 0.0 {
            return Ok(());
        }
        // SAFETY: zeroed ff_effect is valid; the selected union is filled below.
        let mut effect: libc::ff_effect = unsafe { std::mem::zeroed() };
        effect.type_ = FF_RUMBLE;
        effect.id = self.effect_id;
        effect.replay.length = duration_ms as u16;
        let magnitude = (intensity * f64::from(u16::MAX)).round() as u16;
        // SAFETY: libc represents the C union as an aligned integer array;
        // ff_rumble_effect fits within it and FF_RUMBLE selects this member.
        unsafe {
            effect
                .u
                .as_mut_ptr()
                .cast::<libc::ff_rumble_effect>()
                .write(libc::ff_rumble_effect {
                    strong_magnitude: magnitude,
                    weak_magnitude: magnitude,
                })
        };
        // SAFETY: EVIOCSFF reads/writes one initialized ff_effect.
        unsafe { upload_effect(self.file.as_raw_fd(), std::ptr::from_mut(&mut effect)) }
            .map_err(io::Error::from)?;
        self.effect_id = effect.id;
        self.playing = effect.id;
        self.event(effect.id, 1)
    }
    fn play_waveform(&mut self, index: u16, intensity: f64) -> io::Result<()> {
        if !self.custom {
            return Err(io::Error::other("device stores no waveforms"));
        }
        self.stop()?;
        if intensity == 0.0 {
            return Ok(());
        }
        let mut data = index as i16;
        // SAFETY: zeroed ff_effect is valid; the selected union is filled below.
        let mut effect: libc::ff_effect = unsafe { std::mem::zeroed() };
        effect.type_ = FF_PERIODIC;
        effect.id = self.waveform_id;
        // A periodic effect's full scale is 0x7fff.
        let magnitude = (intensity * f64::from(i16::MAX)).round() as i16;
        // SAFETY: as for the rumble, FF_PERIODIC selects ff_periodic_effect;
        // custom_data points at `data`, which outlives the upload below.
        unsafe {
            effect
                .u
                .as_mut_ptr()
                .cast::<libc::ff_periodic_effect>()
                .write(libc::ff_periodic_effect {
                    waveform: FF_CUSTOM,
                    period: 0,
                    magnitude,
                    offset: 0,
                    phase: 0,
                    envelope: std::mem::zeroed(),
                    custom_len: 1,
                    custom_data: &mut data,
                })
        };
        // SAFETY: EVIOCSFF reads/writes one initialized ff_effect.
        unsafe { upload_effect(self.file.as_raw_fd(), std::ptr::from_mut(&mut effect)) }
            .map_err(io::Error::from)?;
        self.waveform_id = effect.id;
        self.playing = effect.id;
        self.event(effect.id, 1)
    }
    fn stop(&mut self) -> io::Result<()> {
        if self.playing >= 0 {
            self.event(self.playing, 0)?;
        }
        Ok(())
    }
}

impl Drop for Evdev {
    fn drop(&mut self) {
        let _ = self.stop();
        for id in [self.effect_id, self.waveform_id] {
            if id >= 0 {
                // SAFETY: EVIOCRMFF takes an integer effect ID belonging to this fd.
                let _ = unsafe { remove_effect(self.file.as_raw_fd(), id as libc::c_ulong) };
            }
        }
    }
}
