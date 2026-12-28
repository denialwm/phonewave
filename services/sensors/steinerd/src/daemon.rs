//! The daemon: follows the sensor hub, runs the sensors someone claims,
//! and turns their readings into the bus properties. The hub is the
//! Snapdragon Sensor Core on a Qualcomm phone, or USF on the Pixel 6's AoC
//! where the boot image's tail describes its registry.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use async_io::Timer;
use async_signal::Signals;
use futures_lite::{StreamExt, future};

use crate::bus::{Bus, Command, Event as Signal, Kind, Props};
use crate::frame::Frame;
use crate::fusion::{Fusion, heading};
use crate::iio;
use crate::light::{LightConfig, RawLightFilter};
use crate::magcal::{self, HardIron};
use crate::orientation::Classifier;
use crate::pb::{self, Value};
use crate::qmi;
use crate::ssc::{self, Attributes, Core, Event, Uid, attr, msg};
use crate::usf::{self, Hub, Registry};

/// Where readings come from: one data type on the sensor hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Accel,
    Gyro,
    /// The gyroscope's bias, which the core tracks while the phone is still.
    GyroCal,
    /// The magnetometer, uncorrected: the phone's own magnets put hundreds
    /// of uT on it.
    Mag,
    /// The magnetometer's hard-iron bias and how well the core knows it,
    /// which the core tracks as the phone turns (a figure 8).
    MagCal,
    /// The core's rotation vector, fused from the accelerometer, gyroscope
    /// and a magnetometer it calibrates itself.
    RotationVector,
    Light,
    /// OnePlus's under-display colour sensor, on phones whose core has no
    /// ambient_light: its readings carry the illuminance among the colour
    /// channels.
    WiseRgb,
    /// Qualcomm QSH colour/RGBC sensor (e.g. Vishay VEML3328), on platforms
    /// whose core has no ambient_light or wise_rgb: values[0] carries the
    /// illuminance in lux.
    Color,
    /// Configured raw front ambient light sensor (active only when the boot
    /// tail supplies `steinerd/light`).
    AmbientLightRaw,
    /// Configured rear/cover ambient light sensor discovered by attributes
    /// (active only when `steinerd/light` defines `back_*`).
    BackLightStrm,
    Proximity,
    // USF only, for now.
    Pressure,
    StepCounter,
    Pickup,
    DoubleTwist,
    SignificantMotion,
}

impl Source {
    const ALL: [Source; 17] = [
        Source::Accel,
        Source::Gyro,
        Source::GyroCal,
        Source::Mag,
        Source::MagCal,
        Source::RotationVector,
        Source::Light,
        Source::WiseRgb,
        Source::Color,
        Source::AmbientLightRaw,
        Source::BackLightStrm,
        Source::Proximity,
        Source::Pressure,
        Source::StepCounter,
        Source::Pickup,
        Source::DoubleTwist,
        Source::SignificantMotion,
    ];

    /// steinerd reads it from the Snapdragon Sensor Core too.
    fn ssc(self) -> bool {
        !matches!(
            self,
            Source::Pressure
                | Source::StepCounter
                | Source::Pickup
                | Source::DoubleTwist
                | Source::SignificantMotion
        )
    }

    fn data_type(self) -> &'static str {
        match self {
            Source::Accel => "accel",
            Source::Gyro => "gyro",
            Source::GyroCal => "gyro_cal",
            Source::Mag => "mag",
            Source::MagCal => "mag_cal",
            Source::RotationVector => "rotv",
            Source::Light => "ambient_light",
            Source::WiseRgb => "wise_rgb",
            Source::Color => "color",
            Source::AmbientLightRaw | Source::BackLightStrm => "",
            Source::Proximity => "proximity",
            Source::Pressure => "pressure",
            Source::StepCounter => "step_count",
            Source::Pickup => "pickup",
            Source::DoubleTwist => "double_twist",
            Source::SignificantMotion => "sig_motion",
        }
    }

    /// The USF sensor type, where USF has one. USF's gyroscope is
    /// calibrated already.
    fn usf_kind(self) -> Option<u32> {
        Some(match self {
            Source::Accel => usf::kind::ACCEL,
            Source::Gyro => usf::kind::GYRO,
            Source::GyroCal | Source::Mag | Source::MagCal => return None,
            Source::RotationVector => usf::kind::ROTATION_VECTOR,
            Source::Light => usf::kind::LIGHT,
            Source::WiseRgb | Source::Color | Source::AmbientLightRaw | Source::BackLightStrm => {
                return None;
            }
            Source::Proximity => usf::kind::PROXIMITY,
            Source::Pressure => usf::kind::PRESSURE,
            Source::StepCounter => usf::kind::STEP_COUNTER,
            // Of the AoC's two pickup sensors, the quick one fires as the
            // phone leaves the table; "Device Pickup" lags by seconds.
            Source::Pickup => usf::kind::QUICK_PICKUP,
            Source::DoubleTwist => usf::kind::DOUBLE_TWIST,
            Source::SignificantMotion => usf::kind::SIGNIFICANT_MOTION,
        })
    }

    /// How to start it on USF: `None` on change; else its slowest period,
    /// but at least once a second for the barometer, whose slowest is 10 s.
    /// (The sensor core says which in its attributes.)
    fn usf_period(self, info: &usf::Info) -> Option<i64> {
        match self {
            _ if info.on_change() => None,
            Source::Pressure => Some(info.max_period_ns.min(NS as i64)),
            _ => Some(info.max_period_ns),
        }
    }
}

/// The physical sensors the local fusion needs, where the hub has no
/// rotation vector of its own.
const FUSION_SOURCES: &[Source] = &[
    Source::Accel,
    Source::Gyro,
    Source::GyroCal,
    Source::Mag,
    Source::MagCal,
];

/// The sources a claim runs. The first gives the readings and says whether
/// the phone has the sensor; the gyroscope's calibration comes along where
/// the core has one, and wise_rgb or color stands in for a missing
/// ambient_light.
fn sources(kind: Kind) -> &'static [Source] {
    match kind {
        Kind::Orientation | Kind::Accel => &[Source::Accel],
        Kind::Gyro => &[Source::Gyro, Source::GyroCal],
        Kind::Compass => &[Source::RotationVector],
        Kind::Light => &[
            Source::Light,
            Source::WiseRgb,
            Source::Color,
            Source::AmbientLightRaw,
            Source::BackLightStrm,
        ],
        Kind::Proximity => &[Source::Proximity],
        Kind::Pressure => &[Source::Pressure],
        Kind::Steps => &[Source::StepCounter],
        Kind::Pickup => &[Source::Pickup],
        Kind::DoubleTwist => &[Source::DoubleTwist],
        Kind::SignificantMotion => &[Source::SignificantMotion],
    }
}

/// Where wise_rgb puts the illuminance in lux among its values: 0 covered,
/// 566 in a room, 2464 under a torch on a OnePlus 15. The first value is
/// the colour temperature, then come the raw and scaled channels.
const WISE_RGB_LUX: usize = 9;

const NS: u64 = 1_000_000_000;
/// The heading is published at most 20 times a second, from a rotation
/// vector that comes 100 times.
const HEADING_NS: u64 = NS / 20;
/// Acceleration and rotation rate are published at most 30 times a second:
/// the core streams the physical sensor's rate to every client, 100 Hz or
/// more while the rotation vector runs.
const MOTION_NS: u64 = NS / 30;

/// The sensor core's timestamp, DSP clock ticks at 19.2 MHz, in ns.
fn ssc_ns(ticks: u64) -> u64 {
    (u128::from(ticks) * 625 / 12) as u64
}

/// Whether a value last published at `at` may be published again at `now`,
/// `every` ns apart; if so, `now` becomes its time.
fn due(at: &mut Option<u64>, now: u64, every: u64) -> bool {
    let due = at.is_none_or(|at| now.wrapping_sub(at) >= every);
    if due {
        *at = Some(now);
    }
    due
}

/// A sensor on USF: its id, how to start it, and its sampling handle while
/// it runs.
#[derive(Clone, Copy, Debug)]
struct UsfSensor {
    id: u32,
    /// `None` on change.
    period_ns: Option<i64>,
    max_range: f32,
    handle: Option<u32>,
}

#[derive(Default)]
struct Sensor {
    uid: Option<Uid>,
    attrs: Option<Attributes>,
    usf: Option<UsfSensor>,
    /// Its attributes came and do not say it is unavailable.
    available: bool,
    /// The hub has answered whether it has it.
    looked_up: bool,
    on: bool,
}

impl Sensor {
    /// How to start it on the sensor core: `None` on change, else the
    /// lowest rate it offers.
    fn rate(&self) -> Option<f32> {
        let attrs = self.attrs.as_ref()?;
        if attrs.on_change() {
            return None;
        }
        attrs.rates().into_iter().reduce(f32::min)
    }

    /// The hub knows it.
    fn known(&self) -> bool {
        self.uid.is_some() || self.usf.is_some()
    }

    /// It can start.
    fn ready(&self) -> bool {
        self.usf.is_some() || self.attrs.is_some()
    }
}

/// The hub a daemon follows.
#[derive(Clone, Copy)]
enum Hubs<'a> {
    Ssc(&'a Core),
    Usf(&'a Hub),
}

/// One reading, in the hub's frame.
enum Reading {
    Accel([f32; 3]),
    Gyro([f32; 3]),
    GyroBias([f32; 3]),
    /// In µT, and the calibration's accuracy, 0 to 3.
    Mag([f32; 3]),
    /// The magnetometer's bias and how well the core knows it, 0-3.
    MagBias([f32; 3], u8),
    /// x, y, z, w, and the heading's accuracy, 0 to 3.
    Rotation([f32; 4], u8),
    Lux(f32),
    Near(bool),
    /// hPa.
    Pressure(f32),
    /// The step counter's count since it started.
    StepCount(u64),
    Fired(Signal),
}

pub struct Daemon {
    pub bus: Bus,
    pub commands: Receiver<Command>,
    pub signals: Signals,
}

enum Wake {
    Core(Result<Core, qmi::Error>),
    Hub(std::io::Result<Hub>),
    Events(Result<Vec<Event>, qmi::Error>),
    Samples(Result<Vec<usf::Sample>, usf::Error>),
    BackScanTimeout,
    Gone,
    Command(Command),
    Stop,
}

#[derive(Default)]
struct State {
    props: Props,
    claims: BTreeMap<Kind, BTreeSet<String>>,
    sensors: BTreeMap<Source, Sensor>,
    classifier: Classifier,
    /// The sensor hub's axes against the screen's.
    frame: Frame,
    /// The magnetometer's axes against the screen's.
    mag_frame: Frame,
    /// The gyroscope's bias in rad/s, as the core last reported it.
    gyro_bias: [f32; 3],
    /// The magnetometer's bias in µT, as `mag_cal` last reported it, and
    /// how well the core knows it (0-3): the heading's accuracy.
    mag_bias: [f32; 3],
    mag_accuracy: u8,
    /// How well the core's own `mag_cal` knows the bias; while it does
    /// not (0), steinerd fits the bias itself.
    core_mag_accuracy: u8,
    hard_iron: HardIron,
    /// Why the last fit missed, said once.
    mag_miss: Option<magcal::Miss>,
    /// The bias last written for the next run.
    mag_saved: Option<[f32; 3]>,
    /// The local rotation vector, while the compass runs where the hub has
    /// no `rotv`. It holds the filter; the last reading of each sensor it
    /// fuses follows.
    fusion: Option<Fusion>,
    fusion_accel: [f32; 3],
    fusion_gyro: [f32; 3],
    fusion_mag: [f32; 3],
    /// When the filter last stepped, in ns.
    fusion_at: Option<u64>,
    /// When each throttled value was last published, in ns.
    heading_at: Option<u64>,
    acceleration_at: Option<u64>,
    rotation_rate_at: Option<u64>,
    /// True between logind PrepareForSleep(true) and PrepareForSleep(false).
    suspended: bool,
    /// True while logind reports `LidClosed` (clamshell closed).
    lid_closed: bool,
    /// The step counter's last count since it started; `None` until its
    /// first report, which is the count it starts from.
    step_count: Option<u64>,
    /// Events not yet sent.
    fired: Vec<Signal>,
    /// Claims to answer once the properties are published.
    replies: Vec<async_channel::Sender<()>>,
    /// Claims that started the orientation, answered with its first
    /// reading.
    first_reading: Vec<async_channel::Sender<()>>,
    /// Device-specific raw/dual ambient light configuration from `steinerd/light`.
    light_cfg: Option<Arc<LightConfig>>,
    /// Smoothing and debounce for configured raw ambient light readings.
    raw_light: RawLightFilter,
    /// Latest valid lux from the configured rear/cover light sensor.
    last_back_lux: Option<f32>,
    /// Latest valid lux from the configured front raw sensor before OLED
    /// leakage subtraction.
    last_front_lux: Option<f32>,
    /// Candidate UIDs still to probe for the configured rear light sensor.
    back_light_scan: VecDeque<Uid>,
    /// The single candidate with an attributes request in flight.
    back_light_scanning: Option<Uid>,
    /// Deadline after which an unanswered attributes probe advances to the next candidate.
    back_light_scan_deadline: Option<Instant>,
    back_light_requested: bool,
    /// When the unfolded rear sensor first waited for a front sample, in ns.
    front_wait_since: Option<u64>,
}

/// How long one wait for the sensor hub lasts before it is logged again.
const CORE_WAIT: Duration = Duration::from_secs(60);
/// How often steinerd looks for the USF device while it is missing.
const HUB_POLL: Duration = Duration::from_secs(1);
/// How often, and how many times, steinerd lists USF's sensors while its
/// drivers come up.
const SETTLE: Duration = Duration::from_millis(500);
const SETTLE_TRIES: usize = 20;
/// Maximum wait for one attributes reply while probing rear light candidates.
const BACK_SCAN_TIMEOUT: Duration = Duration::from_secs(2);
/// SSC standard error event message id (`SNS_STD_MSGID_SNS_STD_ERROR_EVENT`).
const SNS_STD_ERROR_EVENT: u32 = 129;

impl Daemon {
    pub async fn run(mut self) -> Result<(), String> {
        let frame = Frame::load();
        let mut state = State {
            frame,
            mag_frame: Frame::load_mag(frame),
            light_cfg: LightConfig::load().map(Arc::new),
            ..State::default()
        };
        if let Some(registry) = Registry::load() {
            return self.run_usf(&registry, &mut state).await;
        }
        let iio_sensors = iio::Sensors::discover();
        if !iio_sensors.is_empty() {
            eprintln!("steinerd: using Linux IIO backend");
            return self.follow_iio(&iio_sensors, &mut state).await;
        }
        loop {
            let started = Instant::now();
            let wake = future::or(
                async { Wake::Core(Core::connect(CORE_WAIT).await) },
                self.outside(),
            )
            .await;
            let core = match wake {
                Wake::Core(Ok(core)) => core,
                Wake::Core(Err(qmi::Error::Io(ref io)))
                    if io.raw_os_error() == Some(libc::EAFNOSUPPORT) =>
                {
                    return self.wait_iio_or_idle(&mut state).await;
                }
                Wake::Core(Err(e)) => {
                    eprintln!("steinerd: waiting for the sensor core: {e}");
                    if let Some(remaining) = CORE_WAIT.checked_sub(started.elapsed())
                        && !remaining.is_zero()
                    {
                        match future::or(
                            async {
                                Timer::after(remaining).await;
                                Wake::Gone
                            },
                            self.outside(),
                        )
                        .await
                        {
                            Wake::Command(c) => self.idle_command(&mut state, c),
                            Wake::Stop => return Ok(()),
                            _ => {}
                        }
                    }
                    continue;
                }
                Wake::Command(c) => {
                    self.idle_command(&mut state, c);
                    continue;
                }
                Wake::Stop => return Ok(()),
                _ => continue,
            };
            eprintln!("steinerd: sensor core up");
            match self.follow(&core, &mut state).await {
                Ok(()) => {
                    state.stop(Hubs::Ssc(&core)).await;
                    return Ok(());
                }
                Err(e) => eprintln!("steinerd: sensor core lost: {e}"),
            }
            state.lost();
            self.publish(&mut state);
        }
    }

    /// On kernels without QRTR (MediaTek, etc.), briefly waits for late-probing
    /// Linux IIO sensor modules and otherwise idles with zero timers while still
    /// answering D-Bus requests.
    async fn wait_iio_or_idle(&mut self, state: &mut State) -> Result<(), String> {
        for _ in 0..SETTLE_TRIES {
            let wait = async {
                Timer::after(SETTLE).await;
                Wake::Gone
            };
            match future::or(self.outside(), wait).await {
                Wake::Command(c) => self.idle_command(state, c),
                Wake::Stop => return Ok(()),
                _ => {}
            }
            let iio_sensors = iio::Sensors::discover();
            if !iio_sensors.is_empty() {
                eprintln!("steinerd: using Linux IIO backend");
                return self.follow_iio(&iio_sensors, state).await;
            }
        }
        eprintln!("steinerd: no sensor core or IIO sensors available; idling");
        loop {
            match self.outside().await {
                Wake::Command(c) => self.idle_command(state, c),
                Wake::Stop => return Ok(()),
                _ => {}
            }
        }
    }

    /// Follows USF on the AoC: opens its device once it is there, loads the
    /// registry, and starts again whenever the AoC restarts.
    async fn run_usf(&mut self, registry: &Registry, state: &mut State) -> Result<(), String> {
        let mut missing = 0u32;
        loop {
            let open = async {
                match Hub::open(usf::DEVICE).await {
                    Err(e) => {
                        Timer::after(HUB_POLL).await;
                        Wake::Hub(Err(e))
                    }
                    r => Wake::Hub(r),
                }
            };
            // Commands and signals first: the hub can be ready every time.
            let hub = match future::or(self.outside(), open).await {
                Wake::Hub(Ok(hub)) => hub,
                Wake::Hub(Err(e)) => {
                    // Logged once a minute while the AoC is down.
                    if missing.is_multiple_of(CORE_WAIT.as_secs() as u32) {
                        eprintln!("steinerd: waiting for USF at {}: {e}", usf::DEVICE);
                    }
                    missing = missing.wrapping_add(1);
                    continue;
                }
                Wake::Command(c) => {
                    self.idle_command(state, c);
                    continue;
                }
                Wake::Stop => return Ok(()),
                _ => continue,
            };
            missing = 0;
            eprintln!("steinerd: USF up");
            match self.follow_usf(&hub, registry, state).await {
                Ok(()) => {
                    state.stop(Hubs::Usf(&hub)).await;
                    return Ok(());
                }
                Err(e) => eprintln!("steinerd: USF lost: {e}"),
            }
            drop(hub);
            state.lost();
            self.publish(state);
        }
    }

    /// The properties, then the events and the claims' answers since.
    fn publish(&self, state: &mut State) {
        self.bus.publish(&state.props);
        for event in state.fired.drain(..) {
            self.bus.emit(event);
        }
        for reply in state.replies.drain(..) {
            self.bus.reply(reply);
        }
    }

    /// Takes a command while no hub runs: there is nothing to start or
    /// stop.
    fn idle_command(&self, state: &mut State, c: Command) {
        if let Some(ack) = state.command(c) {
            let _ = ack.try_send(());
        }
        self.publish(state);
    }

    /// A command or a stop signal.
    async fn outside(&mut self) -> Wake {
        future::or(
            async {
                match self.commands.recv().await {
                    Ok(c) => Wake::Command(c),
                    Err(_) => Wake::Stop,
                }
            },
            async {
                self.signals.next().await;
                Wake::Stop
            },
        )
        .await
    }

    /// Runs against direct Linux IIO sensors. Polls only while at least one
    /// sensor is claimed and the system is awake; blocks with zero wakeups
    /// while idle.
    async fn follow_iio(
        &mut self,
        sensors: &iio::Sensors,
        state: &mut State,
    ) -> Result<(), String> {
        state.props.has_orientation = sensors.has_accel();
        state.props.has_accel = sensors.has_accel();
        state.props.has_gyro = sensors.has_gyro();
        state.props.has_compass = sensors.has_compass();
        state.props.has_light = sensors.has_light();
        state.props.has_proximity = sensors.has_proximity();
        self.publish(state);

        let started = Instant::now();
        let mut was_light = false;
        let mut was_proximity = false;
        let mut was_compass = false;

        loop {
            let claimed = |kind: Kind| {
                !state.suspended && state.claims.get(&kind).is_some_and(|c| !c.is_empty())
            };
            let want_orient = claimed(Kind::Orientation) && sensors.has_accel();
            let want_accel = claimed(Kind::Accel) && sensors.has_accel();
            let want_gyro = claimed(Kind::Gyro) && sensors.has_gyro();
            let want_compass = claimed(Kind::Compass) && sensors.has_compass();
            let want_light = claimed(Kind::Light) && sensors.has_light();
            let want_prox = claimed(Kind::Proximity) && sensors.has_proximity();

            if was_light && !want_light {
                state.props.light = -1.0;
            }
            if was_proximity && !want_prox {
                state.props.near = false;
            }
            if was_compass && !want_compass {
                state.props.heading = -1.0;
                state.props.heading_accuracy = 0;
            }
            was_light = want_light;
            was_proximity = want_prox;
            was_compass = want_compass;

            let interval = if want_accel || want_gyro {
                Some(Duration::from_millis(33))
            } else if want_compass {
                Some(Duration::from_millis(50))
            } else if want_orient || want_light || want_prox {
                Some(Duration::from_millis(200))
            } else {
                None
            };

            if interval.is_some() {
                let now_ns = started.elapsed().as_nanos() as u64;
                let accel = if want_orient || want_accel || want_compass {
                    sensors.read_accel().map(|(x, y, z)| {
                        let (fx, fy, fz) = state.frame.vector(x as f32, y as f32, z as f32);
                        (f64::from(fx), f64::from(fy), f64::from(fz))
                    })
                } else {
                    None
                };

                if let Some((x, y, z)) = accel {
                    if want_orient {
                        state.orient(x as f32, y as f32, z as f32, now_ns);
                    }
                    if want_accel {
                        state.props.acceleration = (x, y, z);
                    }
                }
                if want_gyro && let Some((x, y, z)) = sensors.read_gyro() {
                    let (fx, fy, fz) = state.frame.vector(x as f32, y as f32, z as f32);
                    state.props.rotation_rate = (f64::from(fx), f64::from(fy), f64::from(fz));
                }
                if want_compass && let (Some(a), Some((mx, my, mz))) = (accel, sensors.read_mag()) {
                    let (fx, fy, fz) = state.mag_frame.vector(mx as f32, my as f32, mz as f32);
                    let m = (f64::from(fx), f64::from(fy), f64::from(fz));
                    if let Some(h) = iio::tilt_heading(a, m) {
                        state.props.heading = (h * 10.0).round() / 10.0 % 360.0;
                        state.props.heading_accuracy = 1;
                    }
                }
                if want_light && let Some(lux) = sensors.read_light() {
                    state.props.light = lux;
                }
                if want_prox && let Some(near) = sensors.read_near() {
                    state.props.near = near;
                }
            }

            self.publish(state);

            let wake = match interval {
                Some(dt) => {
                    future::or(
                        async {
                            Timer::after(dt).await;
                            Wake::Gone
                        },
                        self.outside(),
                    )
                    .await
                }
                None => self.outside().await,
            };

            match wake {
                Wake::Command(c) => {
                    if let Some(ack) = state.command(c) {
                        let _ = ack.try_send(());
                    }
                }
                Wake::Stop => return Ok(()),
                _ => {}
            }
        }
    }

    /// Runs on one core until it goes away (an error) or steinerd stops.
    async fn follow(&mut self, core: &Core, state: &mut State) -> Result<(), String> {
        for source in Source::ALL
            .into_iter()
            .filter(|s| s.ssc() && !s.data_type().is_empty())
        {
            core.request_suids(source.data_type(), true)
                .await
                .map_err(|e| format!("looking up {}: {e}", source.data_type()))?;
        }
        if let Some(cfg) = state.light_cfg.clone() {
            core.request_suids(&cfg.front_data_type, true)
                .await
                .map_err(|e| format!("looking up {}: {e}", cfg.front_data_type))?;
            if let Some(back) = &cfg.back
                && !state.back_light_requested
            {
                state.back_light_requested = true;
                let query = back.data_type.as_deref().unwrap_or("");
                if let Err(e) = core.request_suids_all(query, false).await {
                    eprintln!("steinerd: looking up rear light sensors ({query:?}): {e}");
                }
            }
        }
        loop {
            if state
                .back_light_scan_deadline
                .is_some_and(|at| Instant::now() >= at)
            {
                state.back_light_scanning = None;
                state.back_light_scan_deadline = None;
                state.scan_next_back_light(core).await;
            }
            let scan_deadline = state.back_light_scan_deadline;
            let core_wake = async {
                let events_or_gone = future::or(async { Wake::Events(core.events().await) }, async {
                    let _ = core.gone().await;
                    Wake::Gone
                });
                let scan_timeout = async {
                    match scan_deadline {
                        Some(at) => {
                            Timer::at(at).await;
                            Wake::BackScanTimeout
                        }
                        None => future::pending().await,
                    }
                };
                future::or(events_or_gone, scan_timeout).await
            };
            let mut sleep_ack = None;
            match future::or(core_wake, self.outside()).await {
                Wake::Events(Ok(events)) => {
                    for e in &events {
                        state.event(core, e).await;
                    }
                }
                Wake::Events(Err(e)) => return Err(e.to_string()),
                Wake::BackScanTimeout => {
                    state.back_light_scanning = None;
                    state.back_light_scan_deadline = None;
                    state.scan_next_back_light(core).await;
                }
                Wake::Gone => return Err("it left the bus".into()),
                Wake::Command(c) => sleep_ack = state.command(c),
                Wake::Stop => return Ok(()),
                _ => {}
            }
            state.sync(Hubs::Ssc(core)).await;
            if let Some(ack) = sleep_ack {
                let _ = ack.try_send(());
            }
            self.publish(state);
        }
    }

    /// Runs on one start of the AoC until it stops (an error) or steinerd
    /// stops.
    async fn follow_usf(
        &mut self,
        hub: &Hub,
        registry: &Registry,
        state: &mut State,
    ) -> Result<(), String> {
        hub.load_registry(registry)
            .await
            .map_err(|e| format!("loading the registry: {e}"))?;
        state.discover(hub).await?;
        self.publish(state);
        loop {
            let mut sleep_ack = None;
            // Commands and signals first: under a steady stream of samples
            // the hub is ready every time.
            match future::or(self.outside(), async { Wake::Samples(hub.samples().await) }).await {
                Wake::Samples(Ok(samples)) => {
                    for s in &samples {
                        state.sample(s);
                    }
                }
                Wake::Samples(Err(e)) => return Err(e.to_string()),
                Wake::Command(c) => sleep_ack = state.command(c),
                Wake::Stop => return Ok(()),
                _ => {}
            }
            state.sync(Hubs::Usf(hub)).await;
            if let Some(ack) = sleep_ack {
                let _ = ack.try_send(());
            }
            self.publish(state);
        }
    }
}

impl State {
    fn command(&mut self, c: Command) -> Option<async_channel::Sender<()>> {
        match c {
            Command::Claim(kind, who, reply) => {
                let holders = self.claims.entry(kind).or_default();
                let starts = holders.is_empty();
                holders.insert(who);
                // After a while off, the device may be held any way: the
                // claim returns with a reading taken now.
                if kind == Kind::Orientation && starts && self.props.has_orientation {
                    self.classifier.restart();
                    self.first_reading.push(reply);
                } else {
                    self.replies.push(reply);
                }
                None
            }
            Command::Release(kind, who) => {
                self.claims.entry(kind).or_default().remove(&who);
                self.forget_unclaimed();
                None
            }
            Command::Gone(who) => {
                for holders in self.claims.values_mut() {
                    holders.remove(&who);
                }
                self.forget_unclaimed();
                None
            }
            Command::Suspend(ack) => {
                self.suspended = true;
                Some(ack)
            }
            Command::Resume => {
                self.suspended = false;
                None
            }
            Command::LidClosed(closed) => {
                self.set_lid_closed(closed);
                None
            }
        }
    }

    /// Updates lid state and performs a full dual-ALS reset whenever the
    /// clamshell opens or closes so stale readings from the previous screen
    /// never bleed into the newly active one (while keeping the >250 lux
    /// two-frame confirmation active). Repeated identical states are no-ops.
    fn set_lid_closed(&mut self, closed: bool) {
        if self.lid_closed == closed {
            return;
        }
        self.lid_closed = closed;
        self.raw_light.reset();
        self.last_front_lux = None;
        self.last_back_lux = None;
        self.front_wait_since = None;
    }

    /// Feeds one accelerometer reading, in the screen's frame, to the
    /// orientation, and answers the claims waiting for one.
    fn orient(&mut self, x: f32, y: f32, z: f32, ns: u64) {
        if let Some(o) = self.classifier.feed(x, y, z, ns) {
            self.props.orientation = o;
        }
        self.replies.append(&mut self.first_reading);
    }

    /// No claim waits for a reading no one holds a claim for.
    fn forget_unclaimed(&mut self) {
        if self
            .claims
            .get(&Kind::Orientation)
            .is_none_or(BTreeSet::is_empty)
        {
            self.replies.append(&mut self.first_reading);
        }
    }

    /// The hub went away, and its sensors with it.
    fn lost(&mut self) {
        // No reading comes before it is back.
        self.replies.append(&mut self.first_reading);
        self.sensors.clear();
        self.back_light_scan.clear();
        self.back_light_scanning = None;
        self.back_light_scan_deadline = None;
        self.back_light_requested = false;
        self.raw_light.reset();
        self.last_back_lux = None;
        self.last_front_lux = None;
        self.front_wait_since = None;
        self.step_count = None;
        self.fusion = None;
        self.fusion_at = None;
        self.refresh_has();
    }

    /// The sources a claim runs against this hub. The compass reads the
    /// core's rotation vector where it has one, and runs the local fusion
    /// over the physical sensors once the hub has said it has none; until
    /// then it runs nothing.
    fn sources(&self, kind: Kind) -> &'static [Source] {
        match kind {
            Kind::Compass if !self.has_rotation_vector() => {
                if self.lacks_rotation_vector() {
                    FUSION_SOURCES
                } else {
                    &[]
                }
            }
            _ => sources(kind),
        }
    }

    fn has_rotation_vector(&self) -> bool {
        self.sensors
            .get(&Source::RotationVector)
            .is_some_and(|s| s.known())
    }

    /// The hub has answered, and has no rotation vector.
    fn lacks_rotation_vector(&self) -> bool {
        self.sensors
            .get(&Source::RotationVector)
            .is_some_and(|s| s.looked_up && !s.known())
    }

    fn source_label(&self, source: Source) -> &str {
        match source {
            Source::AmbientLightRaw => self
                .light_cfg
                .as_ref()
                .map_or("raw_light", |cfg| cfg.front_data_type.as_str()),
            Source::BackLightStrm => "back_light",
            _ => source.data_type(),
        }
    }

    /// Starts the claimed sensors that are ready and stops the rest.
    async fn sync(&mut self, hub: Hubs<'_>) {
        for source in Source::ALL {
            let claimed = Kind::ALL.into_iter().any(|kind| {
                self.sources(kind).contains(&source)
                    && self.claims.get(&kind).is_some_and(|c| !c.is_empty())
            });
            // The stand-ins run only once the hub has said it has no
            // preferred light source, so they never start for a moment on a
            // device that has ambient_light (or wise_rgb before color).
            let light_missing = self
                .sensors
                .get(&Source::Light)
                .is_some_and(|s| s.looked_up && !s.available);
            let wise_rgb_missing = self
                .sensors
                .get(&Source::WiseRgb)
                .is_some_and(|s| s.looked_up && !s.available);
            let stand_in = (source == Source::WiseRgb && !light_missing)
                || (source == Source::Color && !(light_missing && wise_rgb_missing));
            let blocked = self.light_blocked(source);
            let label = self.source_label(source).to_owned();
            let sensor = self.sensors.entry(source).or_default();
            if !sensor.known() {
                continue;
            }
            let want = !self.suspended && claimed && !stand_in && !blocked && sensor.ready();
            if want == sensor.on {
                continue;
            }
            let was_on = sensor.on;
            let done = match (hub, sensor.uid, sensor.usf.as_mut()) {
                (Hubs::Ssc(core), Some(uid), _) => if want {
                    core.enable(uid, sensor.rate()).await
                } else {
                    core.disable(uid).await
                }
                .map_err(|e| e.to_string()),
                (Hubs::Usf(hub), _, Some(s)) => if want {
                    if source == Source::StepCounter {
                        self.step_count = None;
                    }
                    hub.start(s.id, s.period_ns)
                        .await
                        .map(|h| s.handle = Some(h))
                } else {
                    match s.handle.take() {
                        Some(h) => hub.stop(s.id, h).await,
                        None => Ok(()),
                    }
                }
                .map_err(|e| e.to_string()),
                _ => continue,
            };
            match done {
                Ok(()) => sensor.on = want,
                Err(e) => {
                    let verb = if want { "starting" } else { "stopping" };
                    eprintln!("steinerd: {verb} {label}: {e}");
                    // A failed stop still leaves no one listening.
                    sensor.on = false;
                }
            }
            let now_on = sensor.on;
            // Nothing reads a stopped sensor: the next claim starts without
            // the last one's reading.
            match source {
                Source::Proximity if !now_on => self.props.near = false,
                Source::BackLightStrm if !now_on && was_on => {
                    self.last_back_lux = None;
                    self.front_wait_since = None;
                    if !self
                        .sensors
                        .get(&Source::AmbientLightRaw)
                        .is_some_and(|s| s.on)
                    {
                        self.props.light = -1.0;
                        self.raw_light.reset();
                    }
                }
                Source::AmbientLightRaw if !now_on && was_on => {
                    self.last_front_lux = None;
                    self.front_wait_since = None;
                    if !self
                        .sensors
                        .get(&Source::BackLightStrm)
                        .is_some_and(|s| s.on)
                    {
                        self.props.light = -1.0;
                        self.raw_light.reset();
                    }
                }
                Source::Light if !now_on && was_on => self.props.light = -1.0,
                _ => {}
            }
        }
        match (
            !self.suspended
                && self
                    .claims
                    .get(&Kind::Compass)
                    .is_some_and(|c| !c.is_empty())
                && self.lacks_rotation_vector(),
            self.fusion.as_mut(),
        ) {
            (true, None) => {
                self.fusion = Some(Fusion::new());
                // The bias a past run fitted, until this one fits again.
                if self.mag_accuracy == 0
                    && let Some(b) = magcal::load()
                {
                    self.mag_bias = b;
                    self.mag_accuracy = 1;
                }
            }
            (false, Some(_)) => {
                self.fusion = None;
                self.fusion_at = None;
            }
            _ => {}
        }
    }

    async fn stop(&mut self, hub: Hubs<'_>) {
        self.claims.clear();
        self.sync(hub).await;
    }

    /// Finds the sensors USF offers, the first of each type.
    async fn discover(&mut self, hub: &Hub) -> Result<(), String> {
        // The drivers come up after the registry loads, over about a
        // second: the list is taken once it stops growing.
        let mut ids = Vec::new();
        for _ in 0..SETTLE_TRIES {
            Timer::after(SETTLE).await;
            let now = hub
                .sensors()
                .await
                .map_err(|e| format!("listing the sensors: {e}"))?;
            if !now.is_empty() && now.len() == ids.len() {
                break;
            }
            ids = now;
        }
        eprintln!("steinerd: USF offers {} sensors", ids.len());
        // USF lists its sensors newest first; the physical ones have the
        // lowest ids.
        let mut infos = Vec::new();
        for id in ids {
            match hub.info(id).await {
                Ok(info) => infos.push(info),
                Err(e) => eprintln!("steinerd: sensor {id}: {e}"),
            }
        }
        infos.sort_by_key(|i| i.id);
        for source in Source::ALL {
            let Some(kind) = source.usf_kind() else {
                continue;
            };
            let Some(info) = infos.iter().find(|i| i.kind == kind) else {
                continue;
            };
            eprintln!("steinerd: {}: {}", source.data_type(), info.name);
            let period_ns = source.usf_period(info);
            self.sensors.insert(
                source,
                Sensor {
                    usf: Some(UsfSensor {
                        id: info.id,
                        period_ns,
                        max_range: info.max_range,
                        handle: None,
                    }),
                    available: true,
                    looked_up: true,
                    ..Sensor::default()
                },
            );
        }
        // USF lists everything at once: what it did not list it lacks.
        for source in Source::ALL {
            self.sensors.entry(source).or_default().looked_up = true;
        }
        self.refresh_has();
        Ok(())
    }

    fn sample(&mut self, s: &usf::Sample) {
        let Some((source, max_range)) = self.sensors.iter().find_map(|(source, sensor)| {
            let u = sensor.usf?;
            (sensor.on && u.handle == Some(s.handle)).then_some((*source, u.max_range))
        }) else {
            return;
        };
        if source == Source::StepCounter {
            if let Some(count) = s.u64() {
                self.reading(Reading::StepCount(count), s.timestamp);
            }
            return;
        }
        let reading = match (source, &s.floats()[..]) {
            (Source::Accel, [x, y, z, ..]) => Reading::Accel([*x, *y, *z]),
            (Source::Gyro, [x, y, z, ..]) => Reading::Gyro([*x, *y, *z]),
            (Source::RotationVector, [x, y, z, w, rest @ ..]) => {
                Reading::Rotation([*x, *y, *z, *w], heading_accuracy(rest.first().copied()))
            }
            (Source::Light, [lux, ..]) => Reading::Lux(*lux),
            // A distance in cm; the sensor's range means nothing in it.
            (Source::Proximity, [cm, ..]) => Reading::Near(*cm < max_range),
            (Source::Pressure, [hpa, ..]) => Reading::Pressure(*hpa),
            (Source::Pickup, _) => Reading::Fired(Signal::Pickup),
            (Source::DoubleTwist, _) => Reading::Fired(Signal::DoubleTwist),
            (Source::SignificantMotion, _) => Reading::Fired(Signal::SignificantMotion),
            _ => return,
        };
        self.reading(reading, s.timestamp);
    }

    async fn event(&mut self, core: &Core, e: &Event) {
        if let Some((data_type, uids)) = ssc::suid_answer(e) {
            let back_query_matches = self
                .light_cfg
                .as_ref()
                .and_then(|c| c.back.as_ref())
                .is_some_and(|back| back.data_type.as_deref().unwrap_or("") == data_type);
            if back_query_matches
                && self.back_light_requested
                && !self
                    .sensors
                    .get(&Source::BackLightStrm)
                    .is_some_and(|s| s.uid.is_some())
            {
                self.queue_back_light_candidates(&uids);
                if self.back_light_scanning.is_none() {
                    self.scan_next_back_light(core).await;
                }
                // A default_only=true lookup returns at most one UID; any
                // empty-type or multi-UID reply came from request_suids_all
                // and must never overwrite a regular source's default UID.
                if data_type.is_empty() || uids.len() > 1 {
                    return;
                }
            } else if data_type.is_empty() {
                return;
            }
            let source = if self
                .light_cfg
                .as_ref()
                .is_some_and(|cfg| cfg.front_data_type == data_type)
            {
                Source::AmbientLightRaw
            } else {
                let Some(source) = Source::ALL
                    .into_iter()
                    .find(|s| s.ssc() && s.data_type() == data_type)
                else {
                    return;
                };
                source
            };
            let sensor = self.sensors.entry(source).or_default();
            let uid = uids.first().copied();
            if sensor.uid == uid && sensor.looked_up {
                return;
            }
            *sensor = Sensor {
                uid,
                looked_up: true,
                ..Sensor::default()
            };
            self.refresh_has();
            if let Some(uid) = uid
                && let Err(e) = core.request_attributes(uid).await
            {
                eprintln!("steinerd: {data_type} attributes: {e}");
            }
            return;
        }
        if e.msg_id == SNS_STD_ERROR_EVENT && self.back_light_scanning == Some(e.uid) {
            self.back_light_scanning = None;
            self.back_light_scan_deadline = None;
            self.scan_next_back_light(core).await;
            return;
        }
        if e.msg_id == msg::ATTRIBUTES && self.back_light_scanning == Some(e.uid) {
            self.back_light_scanning = None;
            self.back_light_scan_deadline = None;
            let attrs = Attributes::decode(&e.payload);
            let matched = self
                .light_cfg
                .as_ref()
                .and_then(|cfg| cfg.back.as_ref())
                .is_some_and(|back| back.matches(&attrs));
            if matched {
                eprintln!(
                    "steinerd: back light: {} {}",
                    attrs.str(attr::VENDOR).unwrap_or("?"),
                    attrs.str(attr::NAME).unwrap_or("?"),
                );
                self.sensors.insert(
                    Source::BackLightStrm,
                    Sensor {
                        uid: Some(e.uid),
                        available: attrs.bool(attr::AVAILABLE) != Some(false),
                        looked_up: true,
                        attrs: Some(attrs),
                        ..Sensor::default()
                    },
                );
                self.back_light_scan.clear();
                self.raw_light.reset();
                self.last_front_lux = None;
                self.last_back_lux = None;
                self.front_wait_since = None;
                self.refresh_has();
            } else {
                self.scan_next_back_light(core).await;
            }
            // Do not swallow attributes for a regular sensor that happened to be
            // queued in the rear-light scan before its own suid_answer arrived.
            if !self
                .sensors
                .iter()
                .any(|(&src, s)| src != Source::BackLightStrm && s.uid == Some(e.uid))
            {
                return;
            }
        }
        let Some(source) = self.route_source_for_uid(e.uid) else {
            return;
        };
        let label = self.source_label(source).to_owned();
        // Packed or one field per value.
        let floats = || -> Vec<f32> {
            pb::Reader::new(&e.payload)
                .filter(|(f, _)| *f == 1)
                .flat_map(|(_, v)| v.floats())
                .collect()
        };
        let reading = match (source, e.msg_id) {
            (_, msg::ATTRIBUTES) => {
                let attrs = Attributes::decode(&e.payload);
                eprintln!(
                    "steinerd: {label}: {} {}",
                    attrs.str(attr::VENDOR).unwrap_or("?"),
                    attrs.str(attr::NAME).unwrap_or("?"),
                );
                if let Some(sensor) = self.sensors.get_mut(&source) {
                    sensor.available = attrs.bool(attr::AVAILABLE) != Some(false);
                    sensor.attrs = Some(attrs);
                }
                self.refresh_has();
                return;
            }
            (Source::Accel, msg::MEASUREMENT) => match floats()[..] {
                [x, y, z, ..] => Reading::Accel([x, y, z]),
                _ => return,
            },
            (Source::Gyro, msg::MEASUREMENT) => match floats()[..] {
                [x, y, z, ..] => Reading::Gyro([x, y, z]),
                _ => return,
            },
            (Source::GyroCal, msg::CALIBRATION) => match floats()[..] {
                [x, y, z, ..] => Reading::GyroBias([x, y, z]),
                _ => return,
            },
            // sns_cal_event: the bias (1), the compensation matrix (2) and
            // the status (3), how well the core knows the bias.
            (Source::MagCal, msg::CALIBRATION) => {
                let accuracy = pb::field(&e.payload, 3)
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(3) as u8;
                match floats()[..] {
                    [x, y, z, ..] => Reading::MagBias([x, y, z], accuracy),
                    _ => return,
                }
            }
            (Source::Mag, msg::MEASUREMENT) => match floats()[..] {
                [x, y, z, ..] => Reading::Mag([x, y, z]),
                _ => return,
            },
            (Source::RotationVector, msg::MEASUREMENT) => {
                let accuracy = pb::field(&e.payload, 2)
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(3) as u8;
                match floats()[..] {
                    [x, y, z, w, ..] => Reading::Rotation([x, y, z, w], accuracy),
                    _ => return,
                }
            }
            (Source::Light | Source::Color, msg::MEASUREMENT) => {
                match pb::field(&e.payload, 1).and_then(|v| v.floats().first().copied()) {
                    Some(lux) => Reading::Lux(lux),
                    None => return,
                }
            }
            (Source::WiseRgb, msg::MEASUREMENT) => match floats().get(WISE_RGB_LUX) {
                Some(&lux) => Reading::Lux(lux),
                None => return,
            },
            (Source::AmbientLightRaw, msg::MEASUREMENT) => {
                let values = floats();
                let Some(front_lux) = self
                    .light_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.front.lux_from_samples(&values))
                else {
                    return;
                };
                self.last_front_lux = Some(front_lux);
                self.front_wait_since = None;
                let Some(lux) =
                    self.feed_fused_light(Source::AmbientLightRaw, ssc_ns(e.timestamp))
                else {
                    return;
                };
                Reading::Lux(lux)
            }
            (Source::BackLightStrm, msg::MEASUREMENT) => {
                let values = floats();
                let Some(back_lux) = self
                    .light_cfg
                    .as_ref()
                    .and_then(|cfg| cfg.back.as_ref())
                    .and_then(|back| back.crgb.lux_from_samples(&values))
                else {
                    return;
                };
                self.last_back_lux = Some(back_lux);
                let Some(lux) = self.feed_fused_light(Source::BackLightStrm, ssc_ns(e.timestamp))
                else {
                    return;
                };
                Reading::Lux(lux)
            }
            (Source::Proximity, msg::PROXIMITY_EVENT) => {
                match pb::field(&e.payload, 1).and_then(Value::as_u64) {
                    Some(near) => Reading::Near(near != 0),
                    None => return,
                }
            }
            _ => return,
        };
        self.reading(reading, ssc_ns(e.timestamp));
    }

    /// One step of the local fusion from whichever reading just came; the
    /// filter keeps the last of each sensor between them. The magnetometer
    /// takes no part while its calibration is unreliable. The step lands in
    /// the heading properties, throttled as the core's rotation vector is.
    fn fuse(
        &mut self,
        ns: u64,
        accel: Option<[f32; 3]>,
        gyro: Option<[f32; 3]>,
        mag: Option<[f32; 3]>,
    ) {
        if let Some(a) = accel {
            self.fusion_accel = a;
        }
        if let Some(g) = gyro {
            self.fusion_gyro = g;
        }
        if let Some(m) = mag {
            self.fusion_mag = m;
        }
        let dt = match self.fusion_at {
            Some(last) => (ns.saturating_sub(last) as f64) / 1e9,
            None => {
                self.fusion_at = Some(ns);
                return;
            }
        };
        self.fusion_at = Some(ns);
        let Some(fusion) = self.fusion.as_mut() else {
            return;
        };
        let mag = if self.mag_accuracy > 0 {
            self.fusion_mag
        } else {
            [0.0; 3]
        };
        fusion.update(self.fusion_gyro, self.fusion_accel, mag, dt as f32);
        let (x, y, z, w) = fusion.quaternion();
        let accuracy = self.mag_accuracy;
        // The quaternion is already in the screen's frame.
        let changed = accuracy != self.props.heading_accuracy;
        if due(&mut self.heading_at, ns, HEADING_NS) || changed {
            self.props.heading = (heading(x, y, z, w) * 10.0).round() / 10.0 % 360.0;
            self.props.heading_accuracy = accuracy;
        }
    }

    /// Takes steinerd's own fit of the magnetometer's bias.
    fn calibrated(&mut self, fit: Result<magcal::Bias, magcal::Miss>) {
        match fit {
            Ok(b) => {
                if b.accuracy != self.mag_accuracy || self.mag_miss.is_some() {
                    eprintln!(
                        "steinerd: magnetometer bias {:.1?} µT, field {:.1} µT, accuracy {}",
                        b.centre, b.radius, b.accuracy
                    );
                }
                self.mag_miss = None;
                // A fit runs every 20 readings while the phone turns: write
                // only when the centre has moved.
                if b.accuracy >= 2
                    && self
                        .mag_saved
                        .is_none_or(|s| magcal::dist(s, b.centre) >= magcal::MOVED)
                {
                    magcal::save(b.centre);
                    self.mag_saved = Some(b.centre);
                }
                self.mag_bias = b.centre;
                self.mag_accuracy = b.accuracy;
            }
            // Said once each time the reason changes, and only while
            // nothing better is known.
            Err(miss) if self.mag_accuracy <= 1 && self.mag_miss != Some(miss) => {
                eprintln!("steinerd: magnetometer not calibrated yet: {miss:?}");
                self.mag_miss = Some(miss);
            }
            Err(_) => {}
        }
    }

    /// Turns one reading, taken at `ns`, into the properties.
    fn reading(&mut self, reading: Reading, ns: u64) {
        match reading {
            Reading::Accel([x, y, z]) => {
                let (x, y, z) = self.frame.vector(x, y, z);
                self.orient(x, y, z, ns);
                // Orientation runs the accelerometer too; its claimants
                // must not be woken by readings they never asked for.
                if self.claims.get(&Kind::Accel).is_some_and(|c| !c.is_empty())
                    && due(&mut self.acceleration_at, ns, MOTION_NS)
                {
                    self.props.acceleration = (x.into(), y.into(), z.into());
                }
                if self.fusion.is_some() {
                    self.fuse(ns, Some([x, y, z]), None, None);
                }
            }
            Reading::Gyro([x, y, z]) => {
                let [bx, by, bz] = self.gyro_bias;
                let (x, y, z) = self.frame.vector(x - bx, y - by, z - bz);
                if self.fusion.is_some() {
                    self.fuse(ns, None, Some([x, y, z]), None);
                }
                if due(&mut self.rotation_rate_at, ns, MOTION_NS) {
                    self.props.rotation_rate = (x.into(), y.into(), z.into());
                }
            }
            Reading::GyroBias(bias) => self.gyro_bias = bias,
            Reading::Mag([x, y, z]) => {
                if self.core_mag_accuracy == 0
                    && self.fusion.is_some()
                    && let Some(fit) = self.hard_iron.feed([x, y, z])
                {
                    self.calibrated(fit);
                }
                let [bx, by, bz] = self.mag_bias;
                let (x, y, z) = self.mag_frame.vector(x - bx, y - by, z - bz);
                if self.fusion.is_some() {
                    self.fuse(ns, None, None, Some([x, y, z]));
                }
            }
            Reading::MagBias(bias, accuracy) => {
                self.core_mag_accuracy = accuracy;
                // An empty mag_cal leaves steinerd's own fit in place.
                if accuracy > 0 {
                    self.mag_bias = bias;
                    self.mag_accuracy = accuracy;
                }
            }
            Reading::Rotation([x, y, z, w], accuracy) => {
                let changed = accuracy != self.props.heading_accuracy;
                if due(&mut self.heading_at, ns, HEADING_NS) || changed {
                    let (x, y, z, w) = self.frame.attitude(x, y, z, w);
                    self.props.heading = (heading(x, y, z, w) * 10.0).round() / 10.0 % 360.0;
                    self.props.heading_accuracy = accuracy;
                }
            }
            Reading::Lux(lux) => self.props.light = f64::from(lux),
            Reading::Near(near) => self.props.near = near,
            Reading::Pressure(hpa) => {
                self.props.pressure = (f64::from(hpa) * 100.0).round() / 100.0;
            }
            Reading::StepCount(count) => {
                if let Some(last) = self.step_count {
                    // A count that went back started again from zero.
                    let new = if count >= last { count - last } else { count };
                    self.props.steps += new;
                }
                self.step_count = Some(count);
            }
            Reading::Fired(event) => self.fired.push(event),
        }
    }

    /// Fuses the configured front raw sensor and optional rear sensor using
    /// the current clamshell lid state from logind. Only runs when
    /// `steinerd/light` is loaded.
    fn feed_fused_light(&mut self, source: Source, ns: u64) -> Option<f32> {
        self.feed_fused_light_with_lid(source, self.lid_closed, ns)
    }

    fn feed_fused_light_with_lid(
        &mut self,
        source: Source,
        lid_closed: bool,
        ns: u64,
    ) -> Option<f32> {
        const FRONT_STARTUP_GRACE_NS: u64 = 2_000_000_000;

        let cfg = self.light_cfg.clone()?;
        self.set_lid_closed(lid_closed);

        let dual_als = cfg.back.is_some() && self.has_back_light();
        if !dual_als {
            if source != Source::AmbientLightRaw {
                return None;
            }
            let front_eff = cfg.effective_front_lux(self.last_front_lux?);
            return self
                .raw_light
                .feed_lux(front_eff, ns)
                .map(|lux| cfg.map_lux(lux));
        }

        let front_active = self
            .sensors
            .get(&Source::AmbientLightRaw)
            .is_some_and(|s| s.available && s.on);
        let back_active = self
            .sensors
            .get(&Source::BackLightStrm)
            .is_some_and(|s| s.available && s.on);

        if !lid_closed
            && source == Source::BackLightStrm
            && self.last_front_lux.is_none()
            && front_active
        {
            let since = *self.front_wait_since.get_or_insert(ns);
            if ns.saturating_sub(since) < FRONT_STARTUP_GRACE_NS {
                return None;
            }
        }

        let last_front_effective = if !lid_closed || self.last_back_lux.is_none() {
            self.last_front_lux.map(|lux| cfg.effective_front_lux(lux))
        } else {
            None
        };

        let back_dominates_open = !lid_closed
            && match (last_front_effective, self.last_back_lux) {
                (Some(f), Some(b)) => cfg.open_back_effective_lux(b) > f,
                (None, Some(_)) => true,
                _ => false,
            };

        // Keep a single dominant sensor driving RawLightFilter at any moment so
        // the non-dominant sensor never re-feeds a stale value (which would
        // self-confirm a single-frame spike or double-step EMA/up_hold).
        if self.raw_light.smoothed.is_none() {
            if !lid_closed {
                let waiting_for_front = self.last_front_lux.is_none()
                    && front_active
                    && self
                        .front_wait_since
                        .is_none_or(|since| ns.saturating_sub(since) < FRONT_STARTUP_GRACE_NS);
                if waiting_for_front {
                    if source != Source::AmbientLightRaw {
                        return None;
                    }
                } else if back_dominates_open {
                    if back_active && source != Source::BackLightStrm {
                        return None;
                    }
                } else if (front_active || self.last_front_lux.is_some())
                    && source != Source::AmbientLightRaw
                {
                    return None;
                }
            } else if (back_active || self.last_back_lux.is_some())
                && source != Source::BackLightStrm
            {
                return None;
            }
        } else if !lid_closed {
            if back_dominates_open {
                if source == Source::AmbientLightRaw && (back_active || self.last_back_lux.is_some())
                {
                    return None;
                }
            } else if source == Source::BackLightStrm
                && (front_active || last_front_effective.is_some())
            {
                return None;
            }
        } else if source == Source::AmbientLightRaw && (back_active || self.last_back_lux.is_some()) {
            return None;
        }

        let fused_real_lux = cfg.fuse_front_back(lid_closed, last_front_effective, self.last_back_lux)?;
        self.raw_light
            .feed_lux(fused_real_lux, ns)
            .map(|lux| cfg.map_lux(lux))
    }

    /// Whether the phone has each sensor, from its first source, or for
    /// light from its stand-in.
    fn refresh_has(&mut self) {
        let configured_raw = self.has_front_light() || self.has_back_light();
        let available = |source| self.sensors.get(&source).is_some_and(|s| s.available);
        let has = |kind| {
            available(sources(kind)[0])
                || (kind == Kind::Light
                    && (available(Source::WiseRgb) || available(Source::Color) || configured_raw))
        };
        self.props.has_orientation = has(Kind::Orientation);
        self.props.has_light = has(Kind::Light);
        self.props.has_proximity = has(Kind::Proximity);
        self.props.has_accel = has(Kind::Accel);
        self.props.has_gyro = has(Kind::Gyro);
        self.props.has_compass = self
            .sensors
            .get(&Source::RotationVector)
            .is_some_and(|s| s.available)
            || (has(Kind::Accel)
                && has(Kind::Gyro)
                && self.sensors.get(&Source::Mag).is_some_and(|s| s.available));
        self.props.has_pressure = has(Kind::Pressure);
        self.props.has_steps = has(Kind::Steps);
        self.props.has_pickup = has(Kind::Pickup);
        self.props.has_double_twist = has(Kind::DoubleTwist);
        self.props.has_significant_motion = has(Kind::SignificantMotion);
    }

    fn has_back_light(&self) -> bool {
        self.light_cfg.as_ref().is_some_and(|cfg| cfg.back.is_some())
            && self
                .sensors
                .get(&Source::BackLightStrm)
                .is_some_and(|s| s.available)
    }

    fn has_front_light(&self) -> bool {
        self.light_cfg.is_some()
            && self
                .sensors
                .get(&Source::AmbientLightRaw)
                .is_some_and(|s| s.available)
    }

    /// Only activates configured raw/rear light paths when `steinerd/light` is
    /// loaded; devices without the file stay on the standard `ambient_light`
    /// path without any changes.
    fn light_blocked(&self, source: Source) -> bool {
        if self.light_cfg.is_none() {
            return matches!(source, Source::AmbientLightRaw | Source::BackLightStrm);
        }
        match source {
            Source::BackLightStrm => !self.has_back_light(),
            Source::AmbientLightRaw => !self.has_front_light(),
            Source::Light | Source::WiseRgb | Source::Color => {
                self.has_back_light() || self.has_front_light()
            }
            _ => false,
        }
    }

    /// Enqueues candidate UIDs for rear-light attribute probing, skipping UIDs
    /// already claimed by non-light sensors or the configured front/rear light.
    fn queue_back_light_candidates(&mut self, uids: &[Uid]) {
        for &uid in uids {
            let claimed_elsewhere = self.sensors.iter().any(|(&src, s)| {
                s.uid == Some(uid)
                    && !matches!(src, Source::Light | Source::WiseRgb | Source::Color)
            });
            if !claimed_elsewhere
                && self.back_light_scanning != Some(uid)
                && !self.back_light_scan.contains(&uid)
            {
                self.back_light_scan.push_back(uid);
            }
        }
    }

    /// Resolves which `Source` owns `uid`, preferring an unblocked source when
    /// a blocked standard light source and `BackLightStrm` share the same UID.
    fn route_source_for_uid(&self, uid: Uid) -> Option<Source> {
        let mut fallback = None;
        for (&src, sensor) in &self.sensors {
            if sensor.uid == Some(uid) {
                if !self.light_blocked(src) {
                    return Some(src);
                }
                fallback.get_or_insert(src);
            }
        }
        fallback
    }

    /// Requests attributes for queued candidates, keeping at most one in flight.
    async fn scan_next_back_light(&mut self, core: &Core) {
        while let Some(uid) = self.back_light_scan.pop_front() {
            match core.request_attributes(uid).await {
                Ok(()) => {
                    self.back_light_scanning = Some(uid);
                    self.back_light_scan_deadline = Some(Instant::now() + BACK_SCAN_TIMEOUT);
                    return;
                }
                Err(e) => {
                    eprintln!("steinerd: back light candidate attributes: {e}");
                }
            }
        }
        self.back_light_scanning = None;
        self.back_light_scan_deadline = None;
    }
}

/// USF's rotation vector carries Android's estimated heading accuracy, in
/// radians (-1 where it has none), as the sensor core's 0-3 status.
fn heading_accuracy(radians: Option<f32>) -> u8 {
    match radians {
        Some(r) if r >= 0.0 && r <= 10f32.to_radians() => 3,
        Some(r) if r >= 0.0 && r <= 30f32.to_radians() => 2,
        Some(r) if r >= 0.0 => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use crate::fusion::heading;

    /// A turn of `degrees` about `axis` as a rotation vector.
    fn turn(axis: [f32; 3], degrees: f32) -> (f32, f32, f32, f32) {
        let (sin, cos) = (degrees.to_radians() / 2.0).sin_cos();
        (axis[0] * sin, axis[1] * sin, axis[2] * sin, cos)
    }

    fn close(a: f64, b: f64) -> bool {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d) < 0.01
    }

    #[test]
    fn flat_heading_follows_the_top_edge() {
        let (x, y, z, w) = turn([0.0, 0.0, 1.0], 0.0);
        assert!(close(heading(x, y, z, w), 0.0));
        // Turned 90 degrees counterclockwise about up: the top edge points
        // west.
        let (x, y, z, w) = turn([0.0, 0.0, 1.0], 90.0);
        assert!(close(heading(x, y, z, w), 270.0));
    }

    #[test]
    fn upright_heading_follows_the_back() {
        // Stood up from flat, facing north: the screen faces south, the
        // back north.
        let (x, y, z, w) = turn([1.0, 0.0, 0.0], 90.0);
        assert!(close(heading(x, y, z, w), 0.0));
    }

    #[test]
    fn sample_from_the_redmagic() {
        // Lying on a desk, steinerctl raw rotv.
        let h = heading(0.0088, -0.0078, -0.938, 0.3465);
        assert!((h - 139.5).abs() < 1.0, "{h}");
    }

    #[test]
    fn suspend_and_resume_toggle_state_and_return_ack() {
        use super::{Command, State};
        use crate::bus::Kind;

        let mut state = State::default();
        assert!(!state.suspended);
        let (reply, _answered) = async_channel::bounded(1);
        assert!(
            state
                .command(Command::Claim(Kind::Orientation, ":1.1".into(), reply))
                .is_none()
        );

        let (tx, _rx) = async_channel::bounded(1);
        assert!(state.command(Command::Suspend(tx)).is_some());
        assert!(state.suspended);

        assert!(state.command(Command::Resume).is_none());
        assert!(!state.suspended);
    }

    #[test]
    fn a_claim_that_starts_the_orientation_waits_for_its_first_reading() {
        use super::{Command, State};
        use crate::bus::Kind;
        use crate::orientation::Orientation;

        const G: f32 = 9.8;
        let claim = |state: &mut State, kind, who: &str| {
            let (reply, answered) = async_channel::bounded(1);
            state.command(Command::Claim(kind, who.into(), reply));
            answered
        };
        let mut state = State::default();
        state.props.has_orientation = true;
        state.orient(0.0, G, 0.0, 0);
        state.command(Command::Release(Kind::Orientation, ":1.0".into()));

        // Turned while the sensor was off.
        let first = claim(&mut state, Kind::Orientation, ":1.1");
        assert!(state.replies.is_empty());
        // Another claim on a running sensor, and another sensor's, are
        // answered with the next publication.
        let second = claim(&mut state, Kind::Orientation, ":1.2");
        let light = claim(&mut state, Kind::Light, ":1.1");
        assert_eq!(state.replies.len(), 2);
        state.orient(-G, 0.0, 0.0, 10_000_000);
        assert_eq!(state.props.orientation, Orientation::LeftUp);
        assert_eq!(state.replies.len(), 3);
        for reply in state.replies.drain(..) {
            reply.try_send(()).unwrap();
        }
        assert!(first.try_recv().is_ok() && second.try_recv().is_ok() && light.try_recv().is_ok());

        // A release answers a claim still waiting.
        state.command(Command::Release(Kind::Orientation, ":1.1".into()));
        state.command(Command::Release(Kind::Orientation, ":1.2".into()));
        let waiting = claim(&mut state, Kind::Orientation, ":1.3");
        assert!(state.replies.is_empty());
        state.command(Command::Gone(":1.3".into()));
        assert_eq!(state.replies.len(), 1);
        drop(waiting);
    }

    fn dual_light_cfg() -> std::sync::Arc<crate::light::LightConfig> {
        std::sync::Arc::new(
            crate::light::LightConfig::parse(
                "\
front_data_type ambient_light_raw
front_offset 0
front_lo_ir 0.07463 -0.059065 -0.041076 -0.053525
front_hi_ir 0.030981 -0.023619 -0.007664 -0.004049
front_ir_threshold 0.1
back_vendor acme
back_name Rear Light Strm
back_offset 4
back_lo_ir 0.11862 -0.0999386 -0.076289 -0.0967038
back_hi_ir 0.0339346 -0.0253902 -0.0019125 -0.0164973
back_ir_threshold 0.1
backlight /sys/class/backlight/test-panel
leakage 2.0 62.0 10.0
open_back_scale 5.0 0.25
open_back_scale 80.0 0.75
open_back_scale 500.0 0.90
curve 0.0 0.32
curve 5.0 23.28
curve 50.0 121.49
curve 100.0 129.56
curve 400.0 172.34
curve 64000.0 10000.00
",
            )
            .unwrap(),
        )
    }

    #[test]
    fn without_light_config_standard_ambient_light_is_untouched() {
        use super::{Attributes, Sensor, Source, State, Uid};
        use crate::ssc::{AttrValue, attr};

        let mut state = State::default();
        assert!(state.light_cfg.is_none());
        let attrs = Attributes(vec![
            (attr::VENDOR, vec![AttrValue::Str("acme".into())]),
            (attr::NAME, vec![AttrValue::Str("TestALS".into())]),
        ]);
        state.sensors.insert(
            Source::Light,
            Sensor {
                uid: Some(Uid { low: 1, high: 0 }),
                looked_up: true,
                available: true,
                attrs: Some(attrs),
                ..Sensor::default()
            },
        );
        state.sensors.insert(
            Source::AmbientLightRaw,
            Sensor {
                uid: Some(Uid { low: 2, high: 0 }),
                available: true,
                on: true,
                ..Sensor::default()
            },
        );
        state.sensors.insert(
            Source::BackLightStrm,
            Sensor {
                uid: Some(Uid { low: 3, high: 0 }),
                available: true,
                on: true,
                ..Sensor::default()
            },
        );
        assert!(!state.has_front_light());
        assert!(!state.has_back_light());
        assert!(!state.light_blocked(Source::Light));
        assert!(state.light_blocked(Source::AmbientLightRaw));
        assert!(state.light_blocked(Source::BackLightStrm));
        state.last_front_lux = Some(100.0);
        assert_eq!(state.feed_fused_light(Source::AmbientLightRaw, 0), None);
    }

    #[test]
    fn configured_light_priority_and_gating() {
        use super::{Sensor, Source, State, Uid};

        let mut state = State {
            light_cfg: Some(dual_light_cfg()),
            ..State::default()
        };
        state.sensors.insert(
            Source::Light,
            Sensor {
                uid: Some(Uid { low: 1, high: 0 }),
                looked_up: true,
                available: true,
                ..Sensor::default()
            },
        );
        // Before raw or rear sensors are discovered, standard Light stays active.
        assert!(!state.light_blocked(Source::Light));
        assert!(state.light_blocked(Source::AmbientLightRaw));
        assert!(state.light_blocked(Source::BackLightStrm));

        state.sensors.insert(
            Source::AmbientLightRaw,
            Sensor {
                uid: Some(Uid { low: 2, high: 0 }),
                available: true,
                ..Sensor::default()
            },
        );
        assert!(state.light_blocked(Source::Light));
        assert!(!state.light_blocked(Source::AmbientLightRaw));

        state.sensors.insert(
            Source::BackLightStrm,
            Sensor {
                uid: Some(Uid { low: 3, high: 0 }),
                available: true,
                ..Sensor::default()
            },
        );
        assert!(!state.light_blocked(Source::BackLightStrm));
        assert!(state.light_blocked(Source::Light));
        assert!(state.light_blocked(Source::WiseRgb));
        assert!(state.light_blocked(Source::Color));
        assert!(!state.light_blocked(Source::AmbientLightRaw));
    }

    #[test]
    fn raw_light_filter_smooths_debounces_and_handles_spikes() {
        use crate::light::RawLightFilter;

        const MS: u64 = 1_000_000;
        const S: u64 = 1_000_000_000;
        let mut f = RawLightFilter::default();
        assert_eq!(f.feed(-1.0, 0), None);
        assert_eq!(f.feed(f32::NAN, 0), None);
        assert_eq!(f.feed(800.0, 0), Some(200.0));
        for i in 0..5 {
            let clear = if i % 2 == 0 { 820.0 } else { 780.0 };
            assert_eq!(f.feed(clear, S + (i as u64 + 1) * S), None);
        }

        // Single-frame >250 lux startup spike needs confirmation.
        let mut spike = RawLightFilter::default();
        assert_eq!(spike.feed_lux(50_000.0, 0), None);
        assert_eq!(spike.feed_lux(2.0, 200 * MS), Some(2.0));

        // Sustained dark dims gradually after 2 s hold, max 40% per step.
        let mut dim = RawLightFilter::default();
        assert_eq!(dim.feed_lux(100.0, 0), Some(100.0));
        let mut published = Vec::new();
        for i in 1..=150 {
            if let Some(lux) = dim.feed_lux(0.0, i * 100 * MS) {
                published.push((i * 100, lux));
            }
        }
        assert!(published.len() >= 4, "{published:?}");
        assert!(published[0].0 >= 2_000);
        assert!((published[0].1 - 60.0).abs() < 0.01);

        // Extreme values near f32::MAX never turn smoothed into NaN/inf.
        let mut extreme = RawLightFilter::default();
        assert_eq!(extreme.feed_lux(10.0, 0), Some(10.0));
        assert_eq!(extreme.feed_lux(f32::MAX, S), None);
        assert!(extreme.smoothed.unwrap().is_finite());

        // Brightening after 500 ms hold.
        let mut bright = RawLightFilter::default();
        assert_eq!(bright.feed_lux(10.0, 0), Some(10.0));
        assert_eq!(bright.feed_lux(1000.0, 2_000 * MS), None);
        assert_eq!(bright.feed_lux(1000.0, 2_450 * MS), None);
        assert!(bright.feed_lux(1000.0, 2_500 * MS).is_some());
    }

    #[test]
    fn dual_als_fusion_respects_lid_state_dominant_source_and_leakage() {
        use super::{Command, Sensor, Source, State};

        const MS: u64 = 1_000_000;
        let cfg = dual_light_cfg();
        let fallback_leak = cfg.leakage.as_ref().unwrap().fallback_lux;
        let mut state = State {
            light_cfg: Some(cfg.clone()),
            ..State::default()
        };
        for source in [Source::AmbientLightRaw, Source::BackLightStrm] {
            state.sensors.insert(
                source,
                Sensor {
                    available: true,
                    on: true,
                    ..Sensor::default()
                },
            );
        }

        // Unfolded rear lamp lifts brightness; interleaved front samples cannot
        // prematurely confirm a single-frame spike.
        state.last_front_lux = Some(fallback_leak + 5.0);
        state.last_back_lux = Some(2.0);
        let base = state
            .feed_fused_light(Source::AmbientLightRaw, 0)
            .expect("initial dim reading");
        assert!((base - cfg.map_lux(5.0)).abs() < 0.1, "{base}");

        state.last_back_lux = Some(1_000.0);
        assert_eq!(state.feed_fused_light(Source::BackLightStrm, 1_000 * MS), None);
        assert_eq!(state.feed_fused_light(Source::AmbientLightRaw, 1_600 * MS), None);
        let lifted = state
            .feed_fused_light(Source::BackLightStrm, 2_000 * MS)
            .expect("rear lamp brightens unfolded screen");
        assert!(lifted > base + 50.0, "lifted={lifted} base={base}");

        // Closing lid resets caches and uses rear sensor directly.
        state.command(Command::LidClosed(true));
        assert!(state.last_front_lux.is_none());
        assert!(state.last_back_lux.is_none());
        assert!(state.raw_light.smoothed.is_none());
        state.last_back_lux = Some(100.0);
        let closed_out = state
            .feed_fused_light(Source::BackLightStrm, 3_000 * MS)
            .expect("closed rear reading");
        assert!((closed_out - cfg.map_lux(100.0)).abs() < 0.05, "{closed_out}");

        // Repeating the same lid state does not wipe caches.
        state.command(Command::LidClosed(true));
        assert_eq!(state.last_back_lux, Some(100.0));
        assert_eq!(state.raw_light.smoothed, Some(100.0));

        // While closed with an active rear sensor, a transient missing rear
        // sample must not let the dark inner front sensor leak into the filter.
        state.last_back_lux = None;
        state.last_front_lux = Some(0.0);
        assert_eq!(
            state.feed_fused_light(Source::AmbientLightRaw, 6_000 * MS),
            None
        );
    }

    #[test]
    fn shared_back_data_type_does_not_clobber_or_misroute_events() {
        use super::{Sensor, Source, State, Uid};

        let cfg = std::sync::Arc::new(
            crate::light::LightConfig::parse(
                "\
front_data_type ambient_light_raw
front_lo_ir 0.1 0 0 0
front_hi_ir 0.05 0 0 0
back_data_type ambient_light
back_name Rear Light Strm
back_lo_ir 0.1 0 0 0
back_hi_ir 0.05 0 0 0
",
            )
            .unwrap(),
        );
        let front_uid = Uid { low: 10, high: 0 };
        let back_uid = Uid { low: 20, high: 0 };
        let mut state = State {
            light_cfg: Some(cfg),
            back_light_requested: true,
            ..State::default()
        };
        state.sensors.insert(
            Source::Light,
            Sensor {
                uid: Some(back_uid),
                looked_up: true,
                available: true,
                ..Sensor::default()
            },
        );
        state.sensors.insert(
            Source::AmbientLightRaw,
            Sensor {
                uid: Some(front_uid),
                looked_up: true,
                available: true,
                ..Sensor::default()
            },
        );
        // Queuing multi-UID reply [back_uid, front_uid] skips front_uid (AmbientLightRaw)
        // while keeping back_uid (even if Light holds it), and never clobbers Light.
        state.queue_back_light_candidates(&[back_uid, front_uid]);
        assert_eq!(state.back_light_scan.len(), 1);
        assert_eq!(state.back_light_scan[0], back_uid);

        // Once BackLightStrm binds back_uid, events route to unblocked BackLightStrm
        // instead of blocked Source::Light.
        state.sensors.insert(
            Source::BackLightStrm,
            Sensor {
                uid: Some(back_uid),
                looked_up: true,
                available: true,
                ..Sensor::default()
            },
        );
        assert!(state.light_blocked(Source::Light));
        assert!(!state.light_blocked(Source::BackLightStrm));
        assert_eq!(state.route_source_for_uid(back_uid), Some(Source::BackLightStrm));
    }
}
