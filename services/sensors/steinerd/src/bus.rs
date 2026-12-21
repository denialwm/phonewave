//! `org.steinerd.Sensors1` on `/org/steinerd`. zbus runs it on its own
//! thread; claims go to the daemon as a `Command`, and the daemon's readings
//! come back as property changes.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use async_executor::LocalExecutor;
use async_io::Timer;
use futures_lite::{StreamExt, future};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

use crate::orientation::Orientation;

pub const NAME: &str = "org.steinerd";
pub const PATH: &str = "/org/steinerd";

/// How long a claim that starts the orientation waits for its first
/// reading; a slower sensor leaves it with the last one.
const FIRST_READING: Duration = Duration::from_millis(250);

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.steinerd.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    InvalidArgs(String),
    Failed(String),
}

/// What a client can claim. A claimed sensor streams; an unclaimed one is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Orientation,
    Light,
    RearLight,
    Rgb,
    RearRgb,
    RearFlicker,
    Proximity,
    Accel,
    Gyro,
    Compass,
    Pressure,
    Steps,
    Pickup,
    DoubleTwist,
    SignificantMotion,
}

impl Kind {
    pub const ALL: [Kind; 15] = [
        Kind::Orientation,
        Kind::Light,
        Kind::RearLight,
        Kind::Rgb,
        Kind::RearRgb,
        Kind::RearFlicker,
        Kind::Proximity,
        Kind::Accel,
        Kind::Gyro,
        Kind::Compass,
        Kind::Pressure,
        Kind::Steps,
        Kind::Pickup,
        Kind::DoubleTwist,
        Kind::SignificantMotion,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Orientation => "orientation",
            Kind::Light => "light",
            Kind::RearLight => "rear-light",
            Kind::Rgb => "rgb",
            Kind::RearRgb => "rear-rgb",
            Kind::RearFlicker => "rear-flicker",
            Kind::Proximity => "proximity",
            Kind::Accel => "accel",
            Kind::Gyro => "gyro",
            Kind::Compass => "compass",
            Kind::Pressure => "pressure",
            Kind::Steps => "steps",
            Kind::Pickup => "pickup",
            Kind::DoubleTwist => "double-twist",
            Kind::SignificantMotion => "significant-motion",
        }
    }

    fn parse(name: &str) -> Result<Self, Error> {
        Kind::ALL
            .into_iter()
            .find(|k| k.name() == name)
            .ok_or_else(|| {
                let names: Vec<_> = Kind::ALL.iter().map(|k| k.name()).collect();
                Error::InvalidArgs(format!("no sensor {name:?}: {}", names.join(", ")))
            })
    }
}

pub enum Command {
    /// Answered once the properties it changes are published.
    Claim(Kind, String, Sender<()>),
    Release(Kind, String),
    /// The client left the bus; its claims go with it.
    Gone(String),
    /// The system is entering sleep; pause sensor streams and signal once off.
    Suspend(Sender<()>),
    /// The system woke from sleep; resume claimed sensor streams.
    Resume,
}

/// One complete sample. Keep the colour vector and the other channels
/// separate on the bus so three-axis clients can read all of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbSample {
    pub rgb: (f64, f64, f64),
    pub clear: f64,
    pub temperature: f64,
    pub clear_raw: f64,
    pub raw: (f64, f64, f64),
    pub wide_raw: f64,
}

impl From<[f64; 6]> for RgbSample {
    fn from([red, green, blue, clear, temperature, clear_raw]: [f64; 6]) -> Self {
        Self {
            rgb: (red, green, blue),
            clear,
            temperature,
            clear_raw,
            raw: (-1., -1., -1.),
            wide_raw: -1.,
        }
    }
}

impl Default for RgbSample {
    fn default() -> Self {
        Self::from([-1.; 6])
    }
}

impl RgbSample {
    pub fn from_counts([temperature, r, g, b, clear_raw, wide_raw]: [f64; 6]) -> Self {
        Self {
            raw: (r, g, b),
            clear_raw,
            wide_raw,
            temperature,
            ..Self::default()
        }
    }
}

/// Two spectral peaks and their magnitudes, then mean, maximum and
/// minimum level. Preserve the sensor's own scale for each channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlickerSample {
    pub peaks: (f64, f64),
    pub magnitudes: (f64, f64),
    pub levels: (f64, f64, f64),
}

impl From<[f64; 7]> for FlickerSample {
    fn from([f1, f2, m1, m2, mean, max, min]: [f64; 7]) -> Self {
        Self {
            peaks: (f1, f2),
            magnitudes: (m1, m2),
            levels: (mean, max, min),
        }
    }
}

impl Default for FlickerSample {
    fn default() -> Self {
        Self::from([-1.; 7])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Props {
    pub has_orientation: bool,
    pub orientation: Orientation,
    pub has_light: bool,
    /// Lux; -1 before the first reading since the sensor started.
    pub light: f64,
    pub has_rear_light: bool,
    pub rear_light: f64,
    pub rear_light_raw: f64,
    pub has_rgb: bool,
    pub rgb: RgbSample,
    pub has_rear_rgb: bool,
    pub rear_rgb: RgbSample,
    pub has_rear_flicker: bool,
    pub rear_flicker: FlickerSample,
    pub has_proximity: bool,
    pub near: bool,
    pub has_accel: bool,
    /// m/s², x to the right edge, y to the top edge, z out of the screen.
    pub acceleration: (f64, f64, f64),
    pub has_gyro: bool,
    /// rad/s about the same axes, counterclockwise looking down each.
    pub rotation_rate: (f64, f64, f64),
    pub has_compass: bool,
    /// Degrees clockwise from magnetic north; -1 before the first reading.
    pub heading: f64,
    /// 0 unreliable, 1 low, 2 medium, 3 high.
    pub heading_accuracy: u8,
    pub has_pressure: bool,
    /// Air pressure in hPa; 0 before the first reading.
    pub pressure: f64,
    pub has_steps: bool,
    /// Steps counted while claimed, since steinerd started.
    pub steps: u64,
    pub has_pickup: bool,
    pub has_double_twist: bool,
    pub has_significant_motion: bool,
}

/// A one-shot event, sent as a signal of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Pickup,
    DoubleTwist,
    SignificantMotion,
}

impl Default for Props {
    fn default() -> Self {
        Self {
            has_orientation: false,
            orientation: Orientation::Undefined,
            has_light: false,
            light: -1.0,
            has_rear_light: false,
            rear_light: -1.0,
            rear_light_raw: -1.0,
            has_rgb: false,
            rgb: RgbSample::default(),
            has_rear_rgb: false,
            rear_rgb: RgbSample::default(),
            has_rear_flicker: false,
            rear_flicker: FlickerSample::default(),
            has_proximity: false,
            near: false,
            has_accel: false,
            acceleration: (0.0, 0.0, 0.0),
            has_gyro: false,
            rotation_rate: (0.0, 0.0, 0.0),
            has_compass: false,
            heading: -1.0,
            heading_accuracy: 0,
            has_pressure: false,
            pressure: 0.0,
            has_steps: false,
            steps: 0,
            has_pickup: false,
            has_double_twist: false,
            has_significant_motion: false,
        }
    }
}

pub struct Sensors {
    /// Behind its own lock, so publishing takes only the interface's read
    /// lock: a claim waiting for its first reading holds one too.
    props: Mutex<Props>,
    commands: Sender<Command>,
}

impl Sensors {
    fn props(&self) -> MutexGuard<'_, Props> {
        self.props.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn send(&self, command: Command) -> Result<(), Error> {
        self.commands
            .send(command)
            .await
            .map_err(|_| Error::Failed("steinerd is stopping".into()))
    }
}

fn sender(header: &Header<'_>) -> Result<String, Error> {
    header
        .sender()
        .map(|s| s.to_string())
        .ok_or_else(|| Error::Failed("no sender".into()))
}

#[interface(name = "org.steinerd.Sensors1")]
impl Sensors {
    /// Starts a sensor for the caller: "orientation", "light",
    /// "proximity", "accel", "gyro", "compass", "pressure", "steps",
    /// "pickup", "double-twist" or "significant-motion". It runs while
    /// anyone holds a claim; a claim ends with Release or when the caller
    /// leaves the bus.
    ///
    /// A claim that starts the orientation returns once its first reading
    /// is published, as iio-sensor-proxy's does: the device may be held any
    /// way after a while with it off.
    async fn claim(&self, sensor: &str, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        let kind = Kind::parse(sensor)?;
        let (reply, answered) = async_channel::bounded(1);
        self.send(Command::Claim(kind, sender(&header)?, reply))
            .await?;
        future::or(
            async {
                let _ = answered.recv().await;
            },
            async {
                Timer::after(FIRST_READING).await;
            },
        )
        .await;
        Ok(())
    }

    async fn release(&self, sensor: &str, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        let kind = Kind::parse(sensor)?;
        self.send(Command::Release(kind, sender(&header)?)).await
    }

    #[zbus(property)]
    fn has_orientation(&self) -> bool {
        self.props().has_orientation
    }

    /// The physical edge pointing up: normal (the top edge), bottom-up,
    /// left-up, right-up, or undefined before the first reading. Lying flat
    /// keeps the last one.
    #[zbus(property)]
    fn orientation(&self) -> &str {
        self.props().orientation.name()
    }

    #[zbus(property)]
    fn has_light(&self) -> bool {
        self.props().has_light
    }

    /// Ambient light in lux; -1 before the first reading.
    #[zbus(property)]
    fn light(&self) -> f64 {
        self.props().light
    }

    #[zbus(property)]
    fn has_rear_light(&self) -> bool {
        self.props().has_rear_light
    }

    /// Rear illuminance in lux, independent of the screen-facing sensor.
    #[zbus(property)]
    fn rear_light(&self) -> f64 {
        self.props().rear_light
    }

    #[zbus(property)]
    fn has_rgb(&self) -> bool {
        self.props().has_rgb
    }

    #[zbus(property)]
    fn rgb(&self) -> (f64, f64, f64) {
        self.props().rgb.rgb
    }

    #[zbus(property)]
    fn rgb_clear(&self) -> f64 {
        self.props().rgb.clear
    }

    #[zbus(property)]
    fn rgb_temperature(&self) -> f64 {
        self.props().rgb.temperature
    }

    #[zbus(property)]
    fn rgb_clear_raw(&self) -> f64 {
        self.props().rgb.clear_raw
    }

    #[zbus(property)]
    fn has_rear_rgb(&self) -> bool {
        self.props().has_rear_rgb
    }

    #[zbus(property)]
    fn rear_rgb(&self) -> (f64, f64, f64) {
        self.props().rear_rgb.rgb
    }

    #[zbus(property)]
    fn rear_rgb_clear(&self) -> f64 {
        self.props().rear_rgb.clear
    }

    #[zbus(property)]
    fn rear_rgb_temperature(&self) -> f64 {
        self.props().rear_rgb.temperature
    }

    #[zbus(property)]
    fn rear_rgb_clear_raw(&self) -> f64 {
        self.props().rear_rgb.clear_raw
    }

    #[zbus(property)]
    fn rear_light_raw(&self) -> f64 {
        self.props().rear_light_raw
    }

    #[zbus(property)]
    fn rgb_raw(&self) -> (f64, f64, f64) {
        self.props().rgb.raw
    }

    #[zbus(property)]
    fn rgb_wide_raw(&self) -> f64 {
        self.props().rgb.wide_raw
    }

    #[zbus(property)]
    fn rear_rgb_raw(&self) -> (f64, f64, f64) {
        self.props().rear_rgb.raw
    }

    #[zbus(property)]
    fn rear_rgb_wide_raw(&self) -> f64 {
        self.props().rear_rgb.wide_raw
    }

    #[zbus(property)]
    fn has_rear_flicker(&self) -> bool {
        self.props().has_rear_flicker
    }

    #[zbus(property)]
    fn rear_flicker(&self) -> (f64, f64) {
        self.props().rear_flicker.peaks
    }

    #[zbus(property)]
    fn rear_flicker_magnitudes(&self) -> (f64, f64) {
        self.props().rear_flicker.magnitudes
    }

    #[zbus(property)]
    fn rear_flicker_levels(&self) -> (f64, f64, f64) {
        self.props().rear_flicker.levels
    }

    #[zbus(property)]
    fn has_proximity(&self) -> bool {
        self.props().has_proximity
    }

    /// Something is close to the screen, like an ear on a call.
    #[zbus(property)]
    fn near(&self) -> bool {
        self.props().near
    }

    #[zbus(property)]
    fn has_accel(&self) -> bool {
        self.props().has_accel
    }

    /// The accelerometer in m/s²: x toward the right edge, y toward the top
    /// edge, z out of the screen. At rest it reads gravity's reaction, about
    /// +9.8 up.
    #[zbus(property)]
    fn acceleration(&self) -> (f64, f64, f64) {
        self.props().acceleration
    }

    #[zbus(property)]
    fn has_gyro(&self) -> bool {
        self.props().has_gyro
    }

    /// The gyroscope in rad/s about the accelerometer's axes, positive
    /// counterclockwise looking down each, its bias taken off.
    #[zbus(property)]
    fn rotation_rate(&self) -> (f64, f64, f64) {
        self.props().rotation_rate
    }

    #[zbus(property)]
    fn has_compass(&self) -> bool {
        self.props().has_compass
    }

    /// Degrees clockwise from magnetic north that the phone faces: its top
    /// edge while it lies nearer flat, its back once it stands nearer
    /// upright. -1 before the first reading.
    #[zbus(property)]
    fn heading(&self) -> f64 {
        self.props().heading
    }

    /// How far the heading can be trusted, as the magnetometer's
    /// calibration stands: 0 unreliable, 1 low, 2 medium, 3 high.
    #[zbus(property)]
    fn heading_accuracy(&self) -> u8 {
        self.props().heading_accuracy
    }

    #[zbus(property)]
    fn has_pressure(&self) -> bool {
        self.props().has_pressure
    }

    /// Air pressure in hPa; 0 before the first reading.
    #[zbus(property)]
    fn pressure(&self) -> f64 {
        self.props().pressure
    }

    #[zbus(property)]
    fn has_steps(&self) -> bool {
        self.props().has_steps
    }

    /// Steps counted while a "steps" claim was held, since steinerd
    /// started.
    #[zbus(property)]
    fn steps(&self) -> u64 {
        self.props().steps
    }

    #[zbus(property)]
    fn has_pickup(&self) -> bool {
        self.props().has_pickup
    }

    #[zbus(property)]
    fn has_double_twist(&self) -> bool {
        self.props().has_double_twist
    }

    #[zbus(property)]
    fn has_significant_motion(&self) -> bool {
        self.props().has_significant_motion
    }

    /// The phone was picked up, while "pickup" is claimed.
    #[zbus(signal)]
    async fn pickup(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// The wrist turned the phone over and back twice, while
    /// "double-twist" is claimed.
    #[zbus(signal)]
    async fn double_twist(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// The phone's holder started walking or riding, while
    /// "significant-motion" is claimed.
    #[zbus(signal)]
    async fn significant_motion(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// What the daemon sends the bus thread.
enum Out {
    Props(Box<Props>),
    Event(Event),
    Reply(Sender<()>),
}

/// The daemon's end of the bus.
pub struct Bus {
    out: Sender<Out>,
}

impl Bus {
    pub async fn serve(ex: &LocalExecutor<'_>, commands: Sender<Command>) -> zbus::Result<Self> {
        let conn = zbus::connection::Builder::system()?
            .serve_at(
                PATH,
                Sensors {
                    props: Mutex::new(Props::default()),
                    commands: commands.clone(),
                },
            )?
            .name(NAME)?
            .build()
            .await?;
        let (out, changes) = async_channel::unbounded();
        ex.spawn(publish(conn.clone(), changes)).detach();
        ex.spawn(follow_clients(conn.clone(), commands.clone()))
            .detach();
        ex.spawn(follow_sleep(conn, commands)).detach();
        Ok(Self { out })
    }

    /// Sets the properties, announcing the ones that changed.
    pub fn publish(&self, props: &Props) {
        // Closed only once steinerd stops.
        let _ = self.out.try_send(Out::Props(Box::new(props.clone())));
    }

    /// Sends one event's signal, after the properties published before it.
    pub fn emit(&self, event: Event) {
        let _ = self.out.try_send(Out::Event(event));
    }

    /// Answers a claim, after the properties published before it.
    pub fn reply(&self, reply: Sender<()>) {
        let _ = self.out.try_send(Out::Reply(reply));
    }
}

/// Tells the daemon about every client that leaves the bus.
async fn follow_clients(conn: Connection, commands: Sender<Command>) {
    let Ok(bus) = zbus::fdo::DBusProxy::new(&conn).await else {
        return;
    };
    let Ok(mut owners) = bus.receive_name_owner_changed().await else {
        return;
    };
    while let Some(change) = owners.next().await {
        let Ok(args) = change.args() else { continue };
        if args.name().starts_with(':') && args.new_owner().is_none() {
            let _ = commands.send(Command::Gone(args.name().to_string())).await;
        }
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait LoginManager {
    fn inhibit(
        &self,
        what: &str,
        who: &str,
        why: &str,
        mode: &str,
    ) -> zbus::Result<zbus::zvariant::OwnedFd>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

async fn inhibit_sleep(manager: &LoginManagerProxy<'_>) -> Option<zbus::zvariant::OwnedFd> {
    match manager
        .inhibit(
            "sleep",
            "steinerd",
            "Pause sensor streams before sleep",
            "delay",
        )
        .await
    {
        Ok(fd) => Some(fd),
        Err(e) => {
            eprintln!("steinerd: sleep inhibitor unavailable: {e}");
            None
        }
    }
}

/// Pauses active sensor streams while the system sleeps so the ADSP sensor
/// core does not wake the SoC during s2idle.
async fn follow_sleep(conn: Connection, commands: Sender<Command>) {
    let Ok(manager) = LoginManagerProxy::new(&conn).await else {
        return;
    };
    let Ok(mut sleep) = manager.receive_prepare_for_sleep().await else {
        return;
    };
    let mut lock = inhibit_sleep(&manager).await;
    while let Some(sig) = sleep.next().await {
        let Ok(args) = sig.args() else { continue };
        if args.start {
            let (tx, rx) = async_channel::bounded(1);
            if commands.send(Command::Suspend(tx)).await.is_ok() {
                let _ = rx.recv().await;
            }
            drop(lock.take());
        } else {
            lock = inhibit_sleep(&manager).await;
            let _ = commands.send(Command::Resume).await;
        }
    }
}

async fn publish(conn: Connection, changes: Receiver<Out>) {
    let mut next = None;
    loop {
        let out = match next.take() {
            Some(out) => out,
            None => match changes.recv().await {
                Ok(out) => out,
                Err(_) => return,
            },
        };
        let done = match out {
            Out::Props(mut p) => {
                // Only the newest properties matter, but no event or answer
                // is lost or sent ahead of them.
                while let Ok(newer) = changes.try_recv() {
                    match newer {
                        Out::Props(newer) => p = newer,
                        event => {
                            next = Some(event);
                            break;
                        }
                    }
                }
                apply(&conn, *p).await
            }
            Out::Event(event) => signal(&conn, event).await,
            Out::Reply(reply) => {
                let _ = reply.try_send(());
                Ok(())
            }
        };
        if let Err(e) = done {
            eprintln!("steinerd: publishing: {e}");
        }
    }
}

async fn signal(conn: &Connection, event: Event) -> zbus::Result<()> {
    let iface = conn.object_server().interface::<_, Sensors>(PATH).await?;
    let e = iface.signal_emitter();
    match event {
        Event::Pickup => Sensors::pickup(e).await,
        Event::DoubleTwist => Sensors::double_twist(e).await,
        Event::SignificantMotion => Sensors::significant_motion(e).await,
    }
}

async fn apply(conn: &Connection, p: Props) -> zbus::Result<()> {
    let iface = conn.object_server().interface::<_, Sensors>(PATH).await?;
    let s = iface.get().await;
    let old = std::mem::replace(&mut *s.props(), p.clone());
    let e = iface.signal_emitter();
    if old.has_orientation != p.has_orientation {
        s.has_orientation_changed(e).await?;
    }
    if old.orientation != p.orientation {
        s.orientation_changed(e).await?;
    }
    if old.has_light != p.has_light {
        s.has_light_changed(e).await?;
    }
    if old.light != p.light {
        s.light_changed(e).await?;
    }
    if old.has_rear_light != p.has_rear_light {
        s.has_rear_light_changed(e).await?;
    }
    if old.rear_light != p.rear_light {
        s.rear_light_changed(e).await?;
    }
    if old.has_rgb != p.has_rgb {
        s.has_rgb_changed(e).await?;
    }
    if old.rgb.rgb != p.rgb.rgb {
        s.rgb_changed(e).await?;
    }
    if old.rgb.clear != p.rgb.clear {
        s.rgb_clear_changed(e).await?;
    }
    if old.rgb.temperature != p.rgb.temperature {
        s.rgb_temperature_changed(e).await?;
    }
    if old.rgb.clear_raw != p.rgb.clear_raw {
        s.rgb_clear_raw_changed(e).await?;
    }
    if old.has_rear_rgb != p.has_rear_rgb {
        s.has_rear_rgb_changed(e).await?;
    }
    if old.rear_rgb.rgb != p.rear_rgb.rgb {
        s.rear_rgb_changed(e).await?;
    }
    if old.rear_rgb.clear != p.rear_rgb.clear {
        s.rear_rgb_clear_changed(e).await?;
    }
    if old.rear_rgb.temperature != p.rear_rgb.temperature {
        s.rear_rgb_temperature_changed(e).await?;
    }
    if old.rear_rgb.clear_raw != p.rear_rgb.clear_raw {
        s.rear_rgb_clear_raw_changed(e).await?;
    }
    if old.rear_light_raw != p.rear_light_raw {
        s.rear_light_raw_changed(e).await?;
    }
    if old.rgb.raw != p.rgb.raw {
        s.rgb_raw_changed(e).await?;
    }
    if old.rgb.wide_raw != p.rgb.wide_raw {
        s.rgb_wide_raw_changed(e).await?;
    }
    if old.rear_rgb.raw != p.rear_rgb.raw {
        s.rear_rgb_raw_changed(e).await?;
    }
    if old.rear_rgb.wide_raw != p.rear_rgb.wide_raw {
        s.rear_rgb_wide_raw_changed(e).await?;
    }
    if old.has_rear_flicker != p.has_rear_flicker {
        s.has_rear_flicker_changed(e).await?;
    }
    if old.rear_flicker.peaks != p.rear_flicker.peaks {
        s.rear_flicker_changed(e).await?;
    }
    if old.rear_flicker.magnitudes != p.rear_flicker.magnitudes {
        s.rear_flicker_magnitudes_changed(e).await?;
    }
    if old.rear_flicker.levels != p.rear_flicker.levels {
        s.rear_flicker_levels_changed(e).await?;
    }
    if old.has_proximity != p.has_proximity {
        s.has_proximity_changed(e).await?;
    }
    if old.near != p.near {
        s.near_changed(e).await?;
    }
    if old.has_accel != p.has_accel {
        s.has_accel_changed(e).await?;
    }
    if old.acceleration != p.acceleration {
        s.acceleration_changed(e).await?;
    }
    if old.has_gyro != p.has_gyro {
        s.has_gyro_changed(e).await?;
    }
    if old.rotation_rate != p.rotation_rate {
        s.rotation_rate_changed(e).await?;
    }
    if old.has_compass != p.has_compass {
        s.has_compass_changed(e).await?;
    }
    if old.heading != p.heading {
        s.heading_changed(e).await?;
    }
    if old.heading_accuracy != p.heading_accuracy {
        s.heading_accuracy_changed(e).await?;
    }
    if old.has_pressure != p.has_pressure {
        s.has_pressure_changed(e).await?;
    }
    if old.pressure != p.pressure {
        s.pressure_changed(e).await?;
    }
    if old.has_steps != p.has_steps {
        s.has_steps_changed(e).await?;
    }
    if old.steps != p.steps {
        s.steps_changed(e).await?;
    }
    if old.has_pickup != p.has_pickup {
        s.has_pickup_changed(e).await?;
    }
    if old.has_double_twist != p.has_double_twist {
        s.has_double_twist_changed(e).await?;
    }
    if old.has_significant_motion != p.has_significant_motion {
        s.has_significant_motion_changed(e).await?;
    }
    Ok(())
}
