//! The daemon: follows the sensor hub, runs the sensors someone claims,
//! and turns their readings into the bus properties. The hub is the
//! Snapdragon Sensor Core on a Qualcomm phone, or USF on the Pixel 6's AoC
//! where the boot image's tail describes its registry.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use async_io::Timer;
use async_signal::Signals;
use futures_lite::{StreamExt, future};

use crate::bus::{Bus, Command, Event as Signal, FlickerSample, Kind, Props, RgbSample};
use crate::frame::Frame;
use crate::fusion::{Fusion, heading};
use crate::iio;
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
    // Optional SSC channels with their own claims. A rear sensor can
    // face a different light source from the display.
    RearLight,
    Rgb,
    RearRgb,
    RearFlicker,
    Proximity,
    // USF only, for now.
    Pressure,
    StepCounter,
    Pickup,
    DoubleTwist,
    SignificantMotion,
}

impl Source {
    const ALL: [Source; 18] = [
        Source::Accel,
        Source::Gyro,
        Source::GyroCal,
        Source::Mag,
        Source::MagCal,
        Source::RotationVector,
        Source::Light,
        Source::WiseRgb,
        Source::RearLight,
        Source::Rgb,
        Source::RearRgb,
        Source::RearFlicker,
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

    fn optical(self) -> bool {
        matches!(
            self,
            Self::RearLight | Self::Rgb | Self::RearRgb | Self::RearFlicker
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
            Source::RearLight => "ambient_light_rear",
            Source::Rgb => "rgb",
            Source::RearRgb => "rgb_rear",
            Source::RearFlicker => "flicker_rear",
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
            Source::WiseRgb
            | Source::RearLight
            | Source::Rgb
            | Source::RearRgb
            | Source::RearFlicker => return None,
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
/// the core has one, and wise_rgb stands in for a missing ambient_light.
fn sources(kind: Kind) -> &'static [Source] {
    match kind {
        Kind::Orientation | Kind::Accel => &[Source::Accel],
        Kind::Gyro => &[Source::Gyro, Source::GyroCal],
        Kind::Compass => &[Source::RotationVector],
        Kind::Light => &[Source::Light, Source::WiseRgb],
        Kind::RearLight => &[Source::RearLight],
        Kind::Rgb => &[Source::Rgb],
        Kind::RearRgb => &[Source::RearRgb],
        Kind::RearFlicker => &[Source::RearFlicker],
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
    /// DSP ticks of the last valid sample in this optical subscription.
    optical_at: Option<u64>,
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

    fn optical_reading(&mut self, source: Source, e: &Event) -> Option<Reading> {
        if !self.on || !self.available || self.optical_at.is_some_and(|at| e.timestamp <= at) {
            return None;
        }
        let oplus = self
            .attrs
            .as_ref()
            .is_some_and(|a| a.oplus_optical(source.data_type()));
        let reading = match source {
            Source::RearLight => {
                let (lux, raw) = ssc::rear_als(&e.payload, oplus)?;
                Reading::RearLux(lux, raw)
            }
            Source::RearFlicker if oplus => {
                let data = ssc::optical_channels(&e.payload)?;
                Reading::RearFlicker(FlickerSample::from(data))
            }
            Source::RearRgb | Source::Rgb => {
                let sample = if oplus {
                    RgbSample::from_counts(ssc::oplus_colour(&e.payload)?)
                } else {
                    RgbSample::from(ssc::optical_channels(&e.payload)?)
                };
                if source == Source::RearRgb {
                    Reading::RearRgb(sample)
                } else {
                    Reading::Rgb(sample)
                }
            }
            _ => return None,
        };
        self.optical_at = Some(e.timestamp);
        Some(reading)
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
    RearLux(f64, f64),
    RearFlicker(FlickerSample),
    Rgb(RgbSample),
    RearRgb(RgbSample),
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
}

/// How long one wait for the sensor hub lasts before it is logged again.
const CORE_WAIT: Duration = Duration::from_secs(60);
/// How often steinerd looks for the USF device while it is missing.
const HUB_POLL: Duration = Duration::from_secs(1);
/// How often, and how many times, steinerd lists USF's sensors while its
/// drivers come up.
const SETTLE: Duration = Duration::from_millis(500);
const SETTLE_TRIES: usize = 20;

impl Daemon {
    pub async fn run(mut self) -> Result<(), String> {
        let frame = Frame::load();
        let mut state = State {
            frame,
            mag_frame: Frame::load_mag(frame),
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
        for source in Source::ALL.into_iter().filter(|s| s.ssc()) {
            core.request_suids(source.data_type(), true)
                .await
                .map_err(|e| format!("looking up {}: {e}", source.data_type()))?;
        }
        loop {
            let core_wake = async {
                future::or(async { Wake::Events(core.events().await) }, async {
                    let _ = core.gone().await;
                    Wake::Gone
                })
                .await
            };
            let mut sleep_ack = None;
            match future::or(core_wake, self.outside()).await {
                Wake::Events(Ok(events)) => {
                    for e in &events {
                        state.event(core, e).await;
                    }
                }
                Wake::Events(Err(e)) => return Err(e.to_string()),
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
        }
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

    // Starting a new stream must not expose stale optical data.
    fn clear_inactive_samples(&mut self) {
        let active = |kind| self.sensors.get(&kind).is_some_and(|s| s.on && s.available);
        if !active(Source::RearLight) {
            self.props.rear_light = -1.;
            self.props.rear_light_raw = -1.;
        }
        if !active(Source::RearFlicker) {
            self.props.rear_flicker = FlickerSample::default();
        }
        if !active(Source::Rgb) {
            self.props.rgb = RgbSample::default();
        }
        if !active(Source::RearRgb) {
            self.props.rear_rgb = RgbSample::default();
        }
    }

    /// The hub went away, and its sensors with it.
    fn lost(&mut self) {
        // No reading comes before it is back.
        self.replies.append(&mut self.first_reading);
        self.sensors.clear();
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

    /// Starts the claimed sensors that are ready and stops the rest.
    async fn sync(&mut self, hub: Hubs<'_>) {
        for source in Source::ALL {
            let claimed = Kind::ALL.into_iter().any(|kind| {
                self.sources(kind).contains(&source)
                    && self.claims.get(&kind).is_some_and(|c| !c.is_empty())
            });
            // The stand-in runs only once the hub has said it has no
            // ambient_light, so it never starts for a moment on a phone
            // that has one.
            let stand_in = source == Source::WiseRgb
                && !self
                    .sensors
                    .get(&Source::Light)
                    .is_some_and(|s| s.looked_up && !s.available);
            let sensor = self.sensors.entry(source).or_default();
            if !sensor.known() {
                continue;
            }
            let want = !self.suspended
                && claimed
                && !stand_in
                && sensor.ready()
                && (!source.optical() || sensor.available);
            if want == sensor.on {
                continue;
            }
            sensor.optical_at = None;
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
                    eprintln!("steinerd: {verb} {}: {e}", source.data_type());
                    // A failed stop still leaves no one listening.
                    sensor.on = false;
                }
            }
            // Nothing reads a stopped sensor: the next claim starts without
            // the last one's reading.
            match source {
                Source::Proximity if !sensor.on => self.props.near = false,
                Source::Light if !sensor.on => self.props.light = -1.0,
                _ => {}
            }
        }
        self.clear_inactive_samples();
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
            let Some(source) = Source::ALL
                .into_iter()
                .find(|s| s.ssc() && s.data_type() == data_type)
            else {
                return;
            };
            let sensor = self.sensors.entry(source).or_default();
            let uid = uids.first().copied();
            if sensor.uid == uid && sensor.looked_up {
                return;
            }
            // A lookup can change its default while the previous sensor
            // still streams. End that subscription before losing its ID.
            // The old sensor may already be gone, so still use the new one
            // if the hub refuses the disable request.
            if sensor.on
                && let Some(previous) = sensor.uid
                && let Err(e) = core.disable(previous).await
            {
                eprintln!("steinerd: stopping previous {data_type}: {e}");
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
        self.ssc_sample(e);
    }

    fn ssc_sample(&mut self, e: &Event) {
        let Some((source, sensor)) = self.sensors.iter_mut().find(|(_, s)| s.uid == Some(e.uid))
        else {
            return;
        };
        let source = *source;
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
                    "steinerd: {}: {} {}",
                    source.data_type(),
                    attrs.str(attr::VENDOR).unwrap_or("?"),
                    attrs.str(attr::NAME).unwrap_or("?"),
                );
                sensor.available = attrs.bool(attr::AVAILABLE) != Some(false)
                    && (source != Source::RearFlicker || attrs.oplus_optical(source.data_type()))
                    && (!source.optical()
                        || (attrs.on_change()
                            && attrs
                                .str(attr::TYPE)
                                .is_none_or(|t| t == source.data_type())));
                sensor.attrs = Some(attrs);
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
            (source, msg::MEASUREMENT) if source.optical() => {
                let Some(reading) = sensor.optical_reading(source, e) else {
                    return;
                };
                reading
            }
            (Source::Light, msg::MEASUREMENT) => {
                match pb::field(&e.payload, 1).and_then(|v| v.floats().first().copied()) {
                    Some(lux) => Reading::Lux(lux),
                    None => return,
                }
            }
            (Source::WiseRgb, msg::MEASUREMENT) => match floats().get(WISE_RGB_LUX) {
                Some(&lux) => Reading::Lux(lux),
                None => return,
            },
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
            Reading::RearLux(lux, raw) => {
                self.props.rear_light = lux;
                self.props.rear_light_raw = raw;
            }
            Reading::RearFlicker(sample) => self.props.rear_flicker = sample,
            Reading::Rgb(sample) => self.props.rgb = sample,
            Reading::RearRgb(sample) => self.props.rear_rgb = sample,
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

    /// Whether the phone has each sensor, from its first source, or for
    /// light from its stand-in.
    fn refresh_has(&mut self) {
        let available = |source| self.sensors.get(&source).is_some_and(|s| s.available);
        let has = |kind| {
            available(sources(kind)[0]) || (kind == Kind::Light && available(Source::WiseRgb))
        };
        self.props.has_orientation = has(Kind::Orientation);
        self.props.has_light = has(Kind::Light);
        self.props.has_rear_light = has(Kind::RearLight);
        self.props.has_rgb = has(Kind::Rgb);
        self.props.has_rear_rgb = has(Kind::RearRgb);
        self.props.has_rear_flicker = has(Kind::RearFlicker);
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
        self.clear_inactive_samples();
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

    #[test]
    fn oplus_channels_never_change_display_illuminance_or_irradiance() {
        use super::{Event, FlickerSample, Kind, RgbSample, Sensor, Source, State, Uid, attr, msg};
        use crate::ssc::{AttrValue::*, Attributes};
        let mut state = State::default();
        let uid = |low| Uid { low, high: 9 };
        for (low, kind, source, vendor, name) in [
            (1, Kind::RearLight, Source::RearLight, "oplus", "tcs3408"),
            (2, Kind::Rgb, Source::Rgb, "ams AG", "TCS3701_RGB"),
            (3, Kind::RearRgb, Source::RearRgb, "oplus", "tcs3408"),
            (
                4,
                Kind::RearFlicker,
                Source::RearFlicker,
                "oplus",
                "tcs3408",
            ),
        ] {
            assert!(source.ssc() && source.usf_kind().is_none());
            assert_eq!(state.sources(kind), &[source]);
            let attrs = Attributes(vec![
                (attr::TYPE, vec![Str(source.data_type().into())]),
                (attr::NAME, vec![Str(name.into())]),
                (attr::VENDOR, vec![Str(vendor.into())]),
                (attr::STREAM_TYPE, vec![Int(1)]),
                (attr::AVAILABLE, vec![Bool(true)]),
            ]);
            state.sensors.insert(
                source,
                Sensor {
                    uid: Some(uid(low)),
                    available: true,
                    on: true,
                    attrs: Some(attrs),
                    ..Sensor::default()
                },
            );
        }
        state.refresh_has();
        assert!(state.props.has_rear_flicker);
        let sample = |low, timestamp, values: &[f32], status| {
            let mut w = crate::pb::Writer::new();
            for v in values {
                w = w.float(1, *v);
            }
            Event {
                uid: uid(low),
                timestamp,
                msg_id: msg::MEASUREMENT,
                payload: w.varint(2, status).finish(),
            }
        };
        state.ssc_sample(&sample(1, 1, &[504., 1023., 10.], 3));
        state.ssc_sample(&sample(
            2,
            1,
            &[4000., 1., 2., 3., 4., 5., 6., 7., 8., 9.],
            3,
        ));
        state.ssc_sample(&sample(
            3,
            1,
            &[5200., 10., 11., 12., 13., 14., 15., 16., 17., 18., 19., 20.],
            3,
        ));
        let flicker = [100., 120., 45., 5., 24., 39., 9.];
        for (at, data, status) in [
            (1, &flicker[..6], 3),
            (2, &flicker[..], 1),
            (3, &[1.; 8][..], 3),
        ] {
            state.ssc_sample(&sample(4, at, data, status));
        }
        assert_eq!(state.props.rear_flicker, FlickerSample::default());
        state.ssc_sample(&sample(4, 3, &flicker, 3));
        state.ssc_sample(&sample(4, 3, &[1.; 7], 3));
        state.ssc_sample(&sample(2, 2, &[1., 2., 3., 4., 5000., 6.], 3));
        assert_eq!(state.props.light, -1.);
        assert_eq!(state.props.rear_light, 504.);
        assert_eq!(state.props.rear_light_raw, 1023.);
        assert_eq!(
            state.props.rgb,
            RgbSample::from_counts([4000., 1., 2., 3., 4., 5.])
        );
        assert_eq!(state.props.rear_rgb.raw, (10., 11., 12.));
        assert_eq!(state.props.rear_rgb.rgb, (-1., -1., -1.));
        assert_eq!(state.props.rear_rgb.clear, -1.);
        assert_eq!(state.props.rear_rgb.clear_raw, 13.);
        assert_eq!(state.props.rear_rgb.wide_raw, 14.);
        assert_eq!(state.props.rear_rgb.temperature, 5200.);
        assert_eq!(state.props.rear_flicker.peaks, (100., 120.));
        assert_eq!(state.props.rear_flicker.magnitudes, (45., 5.));
        assert_eq!(state.props.rear_flicker.levels, (24., 39., 9.));
        state.lost();
        assert!(!state.props.has_rear_flicker);
        assert_eq!(state.props.rear_light_raw, -1.);
        assert_eq!(state.props.rear_rgb, RgbSample::default());
        assert_eq!(state.props.rear_flicker, FlickerSample::default());
    }

    #[test]
    fn independent_optical_claims_and_disconnect() {
        use super::{Kind, RgbSample, Sensor, Source, State, Uid};
        let mut state = State::default();
        for (i, (kind, source, name)) in [
            (Kind::RearLight, Source::RearLight, "ambient_light_rear"),
            (Kind::Rgb, Source::Rgb, "rgb"),
            (Kind::RearRgb, Source::RearRgb, "rgb_rear"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(state.sources(kind), &[source]);
            assert_eq!(source.data_type(), name);
            assert!(source.ssc() && source.usf_kind().is_none());
            state.sensors.insert(
                source,
                Sensor {
                    uid: Some(Uid {
                        low: i as u64 + 1,
                        high: 10,
                    }),
                    on: true,
                    available: true,
                    ..Sensor::default()
                },
            );
        }
        state.refresh_has();
        assert!(!state.props.has_light && state.props.has_rear_light);
        assert!(state.props.has_rgb && state.props.has_rear_rgb);
        let sample = |low, timestamp, data: &[f32]| {
            let mut payload = crate::pb::Writer::new();
            for value in data {
                payload = payload.float(1, *value);
            }
            super::Event {
                uid: Uid { low, high: 10 },
                timestamp,
                msg_id: super::msg::MEASUREMENT,
                payload: payload.varint(2, 3).finish(),
            }
        };
        state.ssc_sample(&sample(1, 10, &[320., 541.]));
        state.ssc_sample(&sample(2, 10, &[1., 2., 3., 4., 5000., 6.]));
        state.ssc_sample(&sample(3, 10, &[7., 8., 9., 10., 6100., 12.]));
        state.ssc_sample(&sample(1, 10, &[800., 0.]));
        state.ssc_sample(&sample(1, 9, &[800., 0.]));
        state.ssc_sample(&sample(2, 12, &[800., 0.]));
        state.ssc_sample(&sample(3, 11, &[7., 8., 9., 10., 6100., f32::NAN]));
        state.ssc_sample(&sample(4, 13, &[1000., 1.]));
        assert_eq!(state.props.light, -1.);
        assert_eq!(state.props.rear_light, 320.);
        assert_eq!(
            state.props.rgb,
            RgbSample::from([1., 2., 3., 4., 5000., 6.])
        );
        assert_eq!(
            state.props.rear_rgb,
            RgbSample::from([7., 8., 9., 10., 6100., 12.])
        );
        state.sensors.get_mut(&Source::RearLight).unwrap().on = false;
        state.ssc_sample(&sample(1, 20, &[777., 0.]));
        assert_eq!(state.props.rear_light, 320.);
        state.lost();
        assert!(!state.props.has_rear_light && !state.props.has_rgb && !state.props.has_rear_rgb);
        assert_eq!(state.props.rear_light, -1.);
        assert_eq!(state.props.rgb, RgbSample::default());
        assert_eq!(state.props.rear_rgb, RgbSample::default());
    }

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
}
