//! Clamshell foldable lid bridge: ADSP `hinge_angle` (or `flip_status`) -> uinput `SW_LID`.
//!
//! On foldables without an AP GPIO or dedicated kernel `SW_LID` input for the
//! hinge, the ADSP Sensor Core fuses the IMUs and hall sensor into
//! `hinge_angle` (0 deg closed, ~180 deg open). This task reads that sensor
//! and publishes `SW_LID` with asymmetric hysteresis: close at <= 5 deg,
//! open at >= 90 deg.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use async_io::Timer;
use futures_lite::future;

use crate::pb;
use crate::ssc::{self, Core, msg};

/// Set to `1` (e.g. via a device systemd drop-in) to enable the hinge bridge.
pub const ENABLE_ENV: &str = "STEINERD_LID";

const CLOSE_ANGLE: f32 = 5.0;
const OPEN_ANGLE: f32 = 90.0;
const UINPUT_DEV: &str = "/dev/uinput";
const UINPUT_MAX_RETRIES: u32 = 5;
const UINPUT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const UINPUT_MAX_BACKOFF: Duration = Duration::from_secs(16);

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_SWBIT: libc::c_ulong = 0x4004_556d;

const EV_SW: u16 = 0x05;
const SW_LID: u16 = 0x00;
const SYN_REPORT: u16 = 0;
const BUS_VIRTUAL: u16 = 0x06;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

const _: () = assert!(std::mem::size_of::<UinputSetup>() == 0x5c);

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LidSensor {
    HingeAngle,
    FlipStatus,
}

impl LidSensor {
    fn name(self) -> &'static str {
        match self {
            Self::HingeAngle => "hinge_angle",
            Self::FlipStatus => "flip_status",
        }
    }

    fn angle_index(self) -> usize {
        match self {
            Self::HingeAngle => 0,
            // flip_status packs [status, angle, ...]
            Self::FlipStatus => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LidState {
    Open,
    Closed,
}

#[derive(Debug, Default)]
struct LidFilter {
    state: Option<LidState>,
}

impl LidFilter {
    /// Applies the measured 5 deg / 90 deg hysteresis. Returns `Some` only
    /// when the logical lid state changes.
    fn update(&mut self, angle: f32) -> Option<LidState> {
        if !angle.is_finite() {
            return None;
        }
        let next = match self.state {
            None if angle <= CLOSE_ANGLE => LidState::Closed,
            None => LidState::Open,
            Some(LidState::Closed) if angle >= OPEN_ANGLE => LidState::Open,
            Some(LidState::Closed) => LidState::Closed,
            Some(LidState::Open) if angle <= CLOSE_ANGLE => LidState::Closed,
            Some(LidState::Open) => LidState::Open,
        };
        let changed = self.state != Some(next);
        self.state = Some(next);
        changed.then_some(next)
    }
}

fn open_uinput() -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(UINPUT_DEV)
}

fn ioctl(fd: libc::c_int, request: libc::c_ulong, arg: libc::c_ulong) -> io::Result<()> {
    // SAFETY: the request and argument are the documented uinput ioctls.
    let r = unsafe { libc::ioctl(fd, request, arg) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn create_uinput() -> io::Result<File> {
    let file = open_uinput()?;
    let fd = file.as_raw_fd();
    ioctl(fd, UI_SET_EVBIT, EV_SW.into())?;
    ioctl(fd, UI_SET_SWBIT, SW_LID.into())?;
    let mut setup = UinputSetup {
        id: InputId {
            bustype: BUS_VIRTUAL,
            vendor: 0x0001,
            product: 0x0001,
            version: 1,
        },
        name: [0; 80],
        ff_effects_max: 0,
    };
    let name = b"hinge lid";
    setup.name[..name.len()].copy_from_slice(name);
    ioctl(fd, UI_DEV_SETUP, (&raw const setup) as libc::c_ulong)?;
    ioctl(fd, UI_DEV_CREATE, 0)?;
    Ok(file)
}

fn write_event(file: &File, kind: u16, code: u16, value: i32) -> io::Result<()> {
    let event = InputEvent {
        time: libc::timeval { tv_sec: 0, tv_usec: 0 },
        kind,
        code,
        value,
    };
    // SAFETY: event is a plain old data struct of the expected size.
    let bytes = unsafe {
        std::slice::from_raw_parts((&raw const event) as *const u8, std::mem::size_of::<InputEvent>())
    };
    let n = unsafe { libc::write(file.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else if n as usize != bytes.len() {
        Err(io::Error::new(io::ErrorKind::WriteZero, "short uinput write"))
    } else {
        Ok(())
    }
}

fn emit_lid(file: &File, closed: bool) -> io::Result<()> {
    write_event(file, EV_SW, SW_LID, i32::from(closed))?;
    write_event(file, 0x00, SYN_REPORT, 0)
}

fn parse_angle(event: &ssc::Event, sensor: LidSensor) -> Option<f32> {
    if event.msg_id != msg::MEASUREMENT {
        return None;
    }
    let value = pb::field(&event.payload, 1)?;
    value.floats().get(sensor.angle_index()).copied()
}

fn uinput_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(4);
    let secs = UINPUT_INITIAL_BACKOFF.as_secs().saturating_mul(1u64 << shift);
    Duration::from_secs(secs.min(UINPUT_MAX_BACKOFF.as_secs()))
}

enum BridgeStop {
    NoHingeSensor,
    Uinput(String),
    Retry(String),
}

async fn bridge(uinput: &mut Option<File>, filter: &mut LidFilter) -> BridgeStop {
    let core = match Core::connect(Duration::from_secs(5)).await {
        Ok(core) => core,
        Err(e) => return BridgeStop::Retry(format!("connect: {e}")),
    };
    let mut sensor = LidSensor::HingeAngle;
    let mut uids = match core.suids("hinge_angle").await {
        Ok(uids) => uids,
        Err(e) => return BridgeStop::Retry(format!("lookup hinge_angle: {e}")),
    };
    if uids.is_empty() {
        match core.suids("flip_status").await {
            Ok(flip) if !flip.is_empty() => {
                sensor = LidSensor::FlipStatus;
                uids = flip;
            }
            Ok(_) => return BridgeStop::NoHingeSensor,
            Err(e) => {
                return BridgeStop::Retry(format!(
                    "lookup hinge_angle: no sensor; lookup flip_status: {e}"
                ));
            }
        }
    }

    if uinput.is_none() {
        match create_uinput() {
            Ok(file) => {
                // Wait for the first real hinge reading before emitting SW_LID
                // so a closed-lid boot does not flash a spurious open event.
                eprintln!("steinerd: lid uinput ready");
                *uinput = Some(file);
            }
            Err(e) => return BridgeStop::Uinput(format!("uinput unavailable: {e}")),
        }
    }

    let uid = uids[0];
    if let Ok(attrs) = core.attributes(uid).await
        && !attrs.on_change()
    {
        eprintln!(
            "steinerd: lid sensor {} does not advertise on-change; enabling without rate",
            sensor.name()
        );
    }
    if let Err(e) = core.enable(uid, None).await {
        return BridgeStop::Retry(format!("enable {}: {e}", sensor.name()));
    }
    eprintln!("steinerd: lid bridge enabled {} uid={uid}", sensor.name());
    loop {
        let batch = future::or(
            async { Some(core.events().await) },
            async {
                Timer::after(Duration::from_secs(5)).await;
                None
            },
        )
        .await;
        let events = match batch {
            Some(Ok(events)) => events,
            Some(Err(e)) => return BridgeStop::Retry(format!("events: {e}")),
            None => continue,
        };
        for event in events {
            if event.uid != uid {
                continue;
            }
            let Some(angle) = parse_angle(&event, sensor) else {
                continue;
            };
            if let Some(state) = filter.update(angle) {
                let closed = state == LidState::Closed;
                let file = uinput.as_ref().expect("uinput created above");
                if let Err(e) = emit_lid(file, closed) {
                    *uinput = None;
                    *filter = LidFilter::default();
                    return BridgeStop::Retry(format!("uinput: {e}"));
                }
                eprintln!(
                    "steinerd: lid {} angle={angle:.1}",
                    if closed { "closed" } else { "open" }
                );
            }
        }
    }
}

fn parse_enabled(value: Option<&OsStr>) -> Result<bool, &OsStr> {
    let Some(raw) = value else {
        return Ok(false);
    };
    let Some(text) = raw.to_str() else {
        return Err(raw);
    };
    match text.trim() {
        "" | "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(raw),
    }
}

/// Returns whether the hinge lid bridge is explicitly enabled via `STEINERD_LID=1`.
pub fn enabled() -> bool {
    let value = std::env::var_os(ENABLE_ENV);
    match parse_enabled(value.as_deref()) {
        Ok(on) => on,
        Err(bad) => {
            eprintln!("steinerd: ignoring invalid {ENABLE_ENV}={bad:?}; expected 1 or 0");
            false
        }
    }
}

/// Starts the hinge lid bridge on its own thread. Call only when [`enabled`]
/// returns true so non-foldable devices open no extra sensor connection.
pub fn spawn() {
    if let Err(e) = std::thread::Builder::new()
        .name("steiner-lid".to_owned())
        .spawn(|| {
            async_io::block_on(async {
                let mut uinput = None;
                let mut filter = LidFilter::default();
                let mut missing_probes = 0u32;
                let mut connect_failures = 0u32;
                let mut uinput_failures = 0u32;
                loop {
                    match bridge(&mut uinput, &mut filter).await {
                        BridgeStop::NoHingeSensor if uinput.is_none() => {
                            missing_probes += 1;
                            if missing_probes >= 5 {
                                break;
                            }
                            Timer::after(Duration::from_secs(3)).await;
                        }
                        BridgeStop::NoHingeSensor => {
                            Timer::after(Duration::from_secs(2)).await;
                        }
                        BridgeStop::Uinput(e) => {
                            uinput_failures += 1;
                            if uinput_failures >= UINPUT_MAX_RETRIES {
                                eprintln!(
                                    "steinerd: lid bridge giving up after {uinput_failures} uinput failures: {e}"
                                );
                                break;
                            }
                            let delay = uinput_backoff(uinput_failures);
                            eprintln!(
                                "steinerd: lid bridge ({uinput_failures}/{UINPUT_MAX_RETRIES}): {e}; retrying in {}s",
                                delay.as_secs()
                            );
                            Timer::after(delay).await;
                        }
                        BridgeStop::Retry(e) if uinput.is_none() && e.starts_with("connect:") => {
                            connect_failures += 1;
                            if connect_failures >= 6 {
                                break;
                            }
                            Timer::after(Duration::from_secs(5)).await;
                        }
                        BridgeStop::Retry(e) => {
                            if uinput.is_some() {
                                uinput_failures = 0;
                            }
                            eprintln!("steinerd: lid bridge: {e}");
                            Timer::after(Duration::from_secs(2)).await;
                        }
                    }
                }
            });
        })
    {
        eprintln!("steinerd: failed to spawn lid bridge thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_with_payload(msg_id: u32, payload: Vec<u8>) -> ssc::Event {
        ssc::Event {
            uid: ssc::Uid { low: 1, high: 2 },
            msg_id,
            timestamp: 0,
            payload,
        }
    }

    #[test]
    fn switch_defaults_off_and_rejects_invalid_values() {
        assert_eq!(parse_enabled(None), Ok(false));
        assert_eq!(parse_enabled(Some(OsStr::new(""))), Ok(false));
        assert_eq!(parse_enabled(Some(OsStr::new("0"))), Ok(false));
        assert_eq!(parse_enabled(Some(OsStr::new(" 0 "))), Ok(false));
        assert_eq!(parse_enabled(Some(OsStr::new("1"))), Ok(true));
        assert_eq!(parse_enabled(Some(OsStr::new(" 1\n"))), Ok(true));
        for bad in ["true", "yes", "on", "2", "-1", "false"] {
            let raw = OsStr::new(bad);
            assert_eq!(parse_enabled(Some(raw)), Err(raw));
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"\xff");
            assert_eq!(parse_enabled(Some(raw)), Err(raw));
        }
    }

    #[test]
    fn parse_angle_selects_expected_slot_per_sensor() {
        let mut packed = Vec::new();
        for v in [1.0f32, 123.5f32] {
            packed.extend_from_slice(&v.to_le_bytes());
        }
        let packed_ev = event_with_payload(msg::MEASUREMENT, pb::Writer::new().bytes(1, &packed).finish());
        assert_eq!(parse_angle(&packed_ev, LidSensor::HingeAngle), Some(1.0));
        assert_eq!(parse_angle(&packed_ev, LidSensor::FlipStatus), Some(123.5));

        let single_ev = event_with_payload(msg::MEASUREMENT, pb::Writer::new().float(1, 42.25).finish());
        assert_eq!(parse_angle(&single_ev, LidSensor::HingeAngle), Some(42.25));
        assert_eq!(parse_angle(&single_ev, LidSensor::FlipStatus), None);

        let wrong_msg = event_with_payload(msg::ATTRIBUTES, pb::Writer::new().float(1, 42.25).finish());
        assert_eq!(parse_angle(&wrong_msg, LidSensor::HingeAngle), None);

        let empty = event_with_payload(msg::MEASUREMENT, Vec::new());
        assert_eq!(parse_angle(&empty, LidSensor::HingeAngle), None);
    }

    #[test]
    fn non_finite_angles_are_ignored() {
        let mut filter = LidFilter::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(filter.update(bad), None);
        }
        assert_eq!(filter.update(0.0), Some(LidState::Closed));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(filter.update(bad), None);
        }
        assert_eq!(filter.update(90.0), Some(LidState::Open));
    }

    #[test]
    fn uinput_backoff_is_exponential_and_capped() {
        assert_eq!(uinput_backoff(1), Duration::from_secs(1));
        assert_eq!(uinput_backoff(2), Duration::from_secs(2));
        assert_eq!(uinput_backoff(3), Duration::from_secs(4));
        assert_eq!(uinput_backoff(4), Duration::from_secs(8));
        assert_eq!(uinput_backoff(5), Duration::from_secs(16));
        assert_eq!(uinput_backoff(99), Duration::from_secs(16));
    }

    #[test]
    fn hysteresis_closes_at_five_and_opens_at_ninety() {
        let mut filter = LidFilter::default();
        assert_eq!(filter.update(179.0), Some(LidState::Open));
        assert_eq!(filter.update(50.0), None);
        assert_eq!(filter.update(5.0), Some(LidState::Closed));
        assert_eq!(filter.update(89.0), None);
        assert_eq!(filter.update(90.0), Some(LidState::Open));
        assert_eq!(filter.update(179.0), None);
    }

    #[test]
    fn startup_closed_is_reported() {
        let mut filter = LidFilter::default();
        assert_eq!(filter.update(0.0), Some(LidState::Closed));
        assert_eq!(filter.update(30.0), None);
        assert_eq!(filter.update(90.0), Some(LidState::Open));
    }
}
