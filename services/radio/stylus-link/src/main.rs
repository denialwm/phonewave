mod bluez;
mod denial;

use async_io::{Async, Timer};
use futures_lite::{FutureExt, StreamExt, future};
use std::{
    collections::HashMap,
    error::Error,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use stylus_link::{
    AFTER_TIMING, ATTR_DOWNLINK, ATTR_INPUT, ATTR_UPLINK, Action, Mirror, NOTIFY_UUIDS,
    STYLUS_MILLIHERTZ, UUID_BUTTON, UUID_CONSOLE, UUID_TIMING, Uplink, device_of, hex, is_sleep,
    is_wake, pressure,
};
use zbus::{
    Connection, MatchRule, MessageStream, fdo::ManagedObjects, message::Type, zvariant::OwnedValue,
};

/// How often a known stylus that is not connected is asked to connect.
const CONNECT_EVERY: Duration = Duration::from_secs(15);
/// The stylus applies the timing only once it is awake after a wake line.
const WAKE_REPLAY: Duration = Duration::from_millis(400);

fn log(msg: impl AsRef<str>) {
    eprintln!("stylus-link: {}", msg.as_ref());
}

enum Event {
    /// The controller announced a new uplink frame.
    Uplink,
    Props {
        path: String,
        iface: String,
        changed: HashMap<String, OwnedValue>,
    },
    /// BlueZ (re)started: look at everything again.
    Bluez,
    Tick,
    Quit,
}

/// The stylus' resolved GATT link.
struct Link {
    device: String,
    /// Characteristic object path -> UUID.
    chars: HashMap<String, String>,
    timing: String,
}

struct Daemon {
    conn: Connection,
    controller: PathBuf,
    /// The stylus' Bluetooth address, kept across restarts so that it is
    /// asked to connect before its characteristics are known this session.
    address: Option<String>,
    address_file: PathBuf,
    link: Option<Link>,
    mirror: Mirror,
    last_seq: Option<u32>,
    next_connect: Instant,
    replay_at: Option<Instant>,
    /// Whether Denial holds the panel at the stylus' rate for us.
    held: bool,
}

/// Holds the panel at the stylus' rate, or lets it go, through Denial.
fn hold_panel(on: bool) {
    let rate = on.then_some(STYLUS_MILLIHERTZ);
    for result in denial::hold(rate) {
        log(format!(
            "refresh {} {result}",
            if on { "hold" } else { "release" }
        ));
    }
}

/// The stylus among BlueZ's devices: a bonded device with the timing
/// characteristic or, before its characteristics are known, the address
/// remembered from an earlier session.
fn find_stylus(objects: &ManagedObjects, address: Option<&str>) -> Option<String> {
    let bonded = |device: &str| {
        objects.iter().any(|(path, ifaces)| {
            path.as_str() == device
                && ifaces.get(bluez::DEVICE).is_some_and(|props| {
                    bluez::flag(props, "Paired") || bluez::flag(props, "Bonded")
                })
        })
    };
    let by_characteristic = objects.iter().find_map(|(path, ifaces)| {
        let props = ifaces.get(bluez::CHARACTERISTIC)?;
        if !bluez::text(props, "UUID")?.eq_ignore_ascii_case(UUID_TIMING) {
            return None;
        }
        let device = device_of(path.as_str())?;
        bonded(device).then(|| device.to_owned())
    });
    by_characteristic.or_else(|| {
        let address = address?;
        objects.iter().find_map(|(path, ifaces)| {
            let props = ifaces.get(bluez::DEVICE)?;
            (bluez::text(props, "Address")?.eq_ignore_ascii_case(address) && bonded(path.as_str()))
                .then(|| path.as_str().to_owned())
        })
    })
}

fn device_props<'a>(
    objects: &'a ManagedObjects,
    device: &str,
) -> Option<&'a HashMap<String, OwnedValue>> {
    objects
        .iter()
        .find(|(path, _)| path.as_str() == device)
        .and_then(|(_, ifaces)| ifaces.get(bluez::DEVICE))
}

impl Daemon {
    fn read_uplink(&self) -> Option<Uplink> {
        let text = fs::read_to_string(self.controller.join(ATTR_UPLINK)).ok()?;
        Uplink::parse(&text)
    }

    fn inject(&self, line: &str) {
        let attr = self.controller.join(ATTR_INPUT);
        if let Err(e) = fs::write(&attr, format!("{line}\n")) {
            log(format!("pen_input {line:?}: {e}"));
        }
    }

    /// The driver refuses with EAGAIN while the controller is off or between
    /// a firmware download and its first frame: wait that out.
    async fn downlink(&self, line: &str) {
        let attr = self.controller.join(ATTR_DOWNLINK);
        for _ in 0..8 {
            match fs::write(&attr, format!("{line}\n")) {
                Ok(()) => {
                    log(format!("downlink {line}"));
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    Timer::after(Duration::from_millis(250)).await;
                }
                Err(e) => {
                    log(format!("downlink {line:?} refused: {e}"));
                    return;
                }
            }
        }
        log(format!("downlink {line:?}: the controller is not awake"));
    }

    async fn apply(&self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Inject(line) => self.inject(&line),
                Action::Downlink(line) => self.downlink(&line).await,
            }
        }
    }

    /// The panel at the stylus' rate while it is awake, so the controller
    /// senses it; back to the user's rate once it sleeps or goes.
    fn awake(&mut self, awake: bool) {
        if self.held != awake {
            self.held = awake;
            hold_panel(awake);
        }
    }

    fn save_address(&self, address: &str) {
        let tmp = self.address_file.with_extension("new");
        if let Err(e) = fs::write(&tmp, format!("{address}\n"))
            .and_then(|()| fs::rename(&tmp, &self.address_file))
        {
            log(format!("cannot save {}: {e}", self.address_file.display()));
        }
    }

    /// The timing block to the stylus, then stock's downlink sequence.
    async fn forward(&mut self, uplink: &Uplink) {
        let Some(link) = &self.link else {
            log(format!(
                "uplink #{} type {} kept: the stylus is not connected",
                uplink.seq, uplink.kind
            ));
            return;
        };
        if let Err(e) = bluez::write(&self.conn, &link.timing, &uplink.payload).await {
            log(format!("timing block #{} not written: {e}", uplink.seq));
            return;
        }
        log(format!(
            "timing block #{} type {} ({} bytes) -> stylus",
            uplink.seq,
            uplink.kind,
            uplink.payload.len()
        ));
        self.mirror.timing_sent();
        for line in AFTER_TIMING {
            self.downlink(line).await;
        }
    }

    async fn uplink(&mut self) {
        let Some(uplink) = self.read_uplink() else {
            log("pen_uplink unreadable");
            return;
        };
        if uplink.seq == 0 || self.last_seq == Some(uplink.seq) {
            return;
        }
        self.last_seq = Some(uplink.seq);
        log(format!(
            "uplink #{} type {}: {}",
            uplink.seq,
            uplink.kind,
            hex(&uplink.payload)
        ));
        self.forward(&uplink).await;
    }

    /// The last frame again, for a stylus that just connected or woke.
    async fn replay(&mut self) {
        if let Some(uplink) = self.read_uplink().filter(|u| u.seq > 0) {
            self.last_seq = Some(uplink.seq);
            self.forward(&uplink).await;
        }
    }

    /// Finds the stylus, asks it to connect when it is due, and resolves
    /// its link once BlueZ has its services.
    async fn refresh(&mut self) {
        if self.link.is_some() {
            return;
        }
        let objects = match bluez::objects(&self.conn).await {
            Ok(o) => o,
            Err(e) => {
                log(format!("cannot ask BlueZ: {e}"));
                return;
            }
        };
        let Some(device) = find_stylus(&objects, self.address.as_deref()) else {
            return;
        };
        let props = device_props(&objects, &device);
        let connected = props.is_some_and(|p| bluez::flag(p, "Connected"));
        let resolved = props.is_some_and(|p| bluez::flag(p, "ServicesResolved"));
        if connected && resolved {
            self.resolve(&device).await;
        } else if !connected && Instant::now() >= self.next_connect {
            self.next_connect = Instant::now() + CONNECT_EVERY;
            // The stylus sleeps while idle and docked: no answer is normal.
            // Once connected, ServicesResolved brings it to resolve().
            let _ = bluez::connect(&self.conn, &device).await;
            self.next_connect = Instant::now() + CONNECT_EVERY;
        }
    }

    async fn resolve(&mut self, device: &str) {
        let objects = match bluez::objects(&self.conn).await {
            Ok(o) => o,
            Err(e) => {
                log(format!("cannot ask BlueZ: {e}"));
                return;
            }
        };
        let prefix = format!("{device}/");
        let chars: HashMap<String, String> = objects
            .iter()
            .filter(|(path, _)| path.as_str().starts_with(&prefix))
            .filter_map(|(path, ifaces)| {
                let uuid = bluez::text(ifaces.get(bluez::CHARACTERISTIC)?, "UUID")?;
                Some((path.as_str().to_owned(), uuid.to_ascii_lowercase()))
            })
            .collect();
        let Some(timing) = chars
            .iter()
            .find(|(_, uuid)| uuid.as_str() == UUID_TIMING)
            .map(|(path, _)| path.clone())
        else {
            log(format!("{device}: no timing characteristic yet"));
            return;
        };
        for uuid in NOTIFY_UUIDS {
            for (path, _) in chars.iter().filter(|(_, u)| u.as_str() == uuid) {
                if let Err(e) = bluez::start_notify(&self.conn, path).await {
                    log(format!("notifications of {uuid}: {e}"));
                }
            }
        }
        if let Some(address) =
            device_props(&objects, device).and_then(|p| bluez::text(p, "Address"))
        {
            if self.address.as_deref() != Some(address) {
                self.address = Some(address.to_owned());
                self.save_address(address);
            }
        }
        log(format!(
            "stylus connected: {} characteristics, notifications on",
            chars.len()
        ));
        self.link = Some(Link {
            device: device.to_owned(),
            chars,
            timing,
        });
        // it answered, so it is awake
        self.awake(true);
        self.replay().await;
    }

    async fn drop_link(&mut self) {
        if self.link.take().is_some() {
            log("stylus disconnected");
            self.awake(false);
            let actions = self.mirror.reset();
            self.apply(actions).await;
            self.next_connect = Instant::now() + CONNECT_EVERY;
        }
    }

    async fn notification(&mut self, uuid: &str, data: &[u8]) {
        match uuid {
            UUID_TIMING => {
                if let Some(value) = pressure(data) {
                    let actions = self.mirror.pressure(value);
                    self.apply(actions).await;
                    return;
                }
            }
            UUID_BUTTON => {
                let actions = self.mirror.button(data);
                self.apply(actions).await;
                return;
            }
            UUID_CONSOLE => {
                let text = String::from_utf8_lossy(data);
                log(format!("stylus: {}", text.trim_end()));
                if is_wake(&text) {
                    self.awake(true);
                    self.replay_at = Some(Instant::now() + WAKE_REPLAY);
                } else if is_sleep(&text) {
                    self.awake(false);
                }
                return;
            }
            _ => {}
        }
        log(format!("notify {uuid}: {}", hex(data)));
    }

    async fn props(&mut self, path: String, iface: String, changed: HashMap<String, OwnedValue>) {
        if iface == bluez::CHARACTERISTIC {
            let Some(uuid) = self.link.as_ref().and_then(|l| l.chars.get(&path)).cloned() else {
                return;
            };
            if let Some(data) = changed.get("Value").and_then(bluez::bytes) {
                self.notification(&uuid, &data).await;
            }
        } else if iface == bluez::DEVICE {
            let ours = self.link.as_ref().is_some_and(|l| l.device == path);
            let flag = |name| changed.get(name).and_then(|v| bool::try_from(v).ok());
            if ours && (flag("Connected") == Some(false) || flag("ServicesResolved") == Some(false))
            {
                self.drop_link().await;
            } else if !ours && flag("ServicesResolved") == Some(true) {
                // maybe the stylus, maybe a device that reveals it is one
                self.refresh().await;
            }
        }
    }

    async fn tick(&mut self) {
        if self.replay_at.is_some_and(|at| at <= Instant::now()) {
            self.replay_at = None;
            log("stylus awake: timing again");
            self.replay().await;
        }
        if self.link.is_none() && Instant::now() >= self.next_connect {
            self.refresh().await;
            self.next_connect = self.next_connect.max(Instant::now() + CONNECT_EVERY);
        }
    }

    async fn run(&mut self, events: async_channel::Receiver<Event>) {
        loop {
            let mut next = self.replay_at;
            if self.link.is_none() {
                next = Some(next.map_or(self.next_connect, |r| r.min(self.next_connect)));
            }
            let event = events
                .recv()
                .or(async {
                    match next {
                        Some(at) => Timer::at(at).await,
                        None => future::pending().await,
                    };
                    Ok(Event::Tick)
                })
                .await
                .unwrap_or(Event::Quit);
            match event {
                Event::Uplink => self.uplink().await,
                Event::Props {
                    path,
                    iface,
                    changed,
                } => self.props(path, iface, changed).await,
                Event::Bluez => {
                    self.drop_link().await;
                    self.next_connect = Instant::now();
                    self.refresh().await;
                }
                Event::Tick => self.tick().await,
                Event::Quit => {
                    self.awake(false);
                    return;
                }
            }
        }
    }
}

/// The touch controller that brokers an OPP stylus.
fn controller() -> Option<PathBuf> {
    let mut e = udev::Enumerator::new().ok()?;
    e.match_attribute(ATTR_UPLINK, "*").ok()?;
    let device = e.scan_devices().ok()?.next()?;
    Some(device.syspath().to_owned())
}

/// The touch controller, once its driver has bound: the service starts
/// with the boot, maybe before the driver's module is loaded.
fn wait_for_controller() -> Result<PathBuf, Box<dyn Error>> {
    // listening first, so that a bind between the look and the monitor is not lost
    let monitor = udev::MonitorBuilder::new()?
        .match_subsystem("spi")?
        .listen()?;
    if let Some(found) = controller() {
        return Ok(found);
    }
    log("waiting for a touch controller with pen_uplink");
    let socket = Async::new(monitor)?;
    future::block_on(async {
        loop {
            socket.readable().await?;
            for _ in socket.get_ref().iter() {}
            if let Some(found) = controller() {
                return Ok(found);
            }
        }
    })
}

async fn watch_udev(
    controller: PathBuf,
    tx: async_channel::Sender<Event>,
) -> Result<(), Box<dyn Error>> {
    let socket = Async::new(udev::MonitorBuilder::new()?.listen()?)?;
    loop {
        socket.readable().await?;
        for event in socket.get_ref().iter() {
            if event.event_type() == udev::EventType::Change
                && same_device(event.syspath(), &controller)
            {
                tx.send(Event::Uplink).await?;
            }
        }
    }
}

fn same_device(a: &Path, b: &Path) -> bool {
    a == b || fs::canonicalize(a).ok() == fs::canonicalize(b).ok()
}

async fn watch_bluez(
    conn: &Connection,
    tx: async_channel::Sender<Event>,
) -> Result<(), Box<dyn Error>> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(bluez::SERVICE)?
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    while let Some(msg) = stream.next().await {
        let msg = msg?;
        let Some(path) = msg.header().path().map(|p| p.as_str().to_owned()) else {
            continue;
        };
        let Ok((iface, changed, _)) = msg
            .body()
            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
        else {
            continue;
        };
        if iface == bluez::DEVICE || iface == bluez::CHARACTERISTIC {
            tx.send(Event::Props {
                path,
                iface,
                changed,
            })
            .await?;
        }
    }
    Ok(())
}

async fn watch_bluez_owner(
    conn: &Connection,
    tx: async_channel::Sender<Event>,
) -> Result<(), Box<dyn Error>> {
    let bus = zbus::fdo::DBusProxy::new(conn).await?;
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, bluez::SERVICE)])
        .await?;
    while let Some(change) = owners.next().await {
        if change.args()?.new_owner().is_some() {
            log("BlueZ started");
            tx.send(Event::Bluez).await?;
        }
    }
    Ok(())
}

async fn quit_on_signal(tx: async_channel::Sender<Event>) -> Result<(), Box<dyn Error>> {
    let mut signals =
        async_signal::Signals::new([async_signal::Signal::Term, async_signal::Signal::Int])?;
    signals.next().await;
    tx.send(Event::Quit).await?;
    future::pending().await
}

fn main() -> Result<(), Box<dyn Error>> {
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "--version" => println!("stylus-link {}", env!("CARGO_PKG_VERSION")),
            "--help" => println!(
                "stylus-link\nPasses an OPP stylus' handshake between the touch controller \
                 (pen_uplink, pen_downlink, pen_input) and the stylus' Bluetooth link."
            ),
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
        return Ok(());
    }
    let controller = wait_for_controller()?;
    let state = std::env::var_os("STATE_DIRECTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/var/lib/stylus-link".into());
    let address_file = state.join("stylus");
    let address = fs::read_to_string(&address_file)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());

    future::block_on(async {
        let conn = zbus::connection::Builder::system()?.build().await?;
        let (tx, rx) = async_channel::unbounded();
        // the watchers first, so that nothing between the first look and them is lost
        let udev_watch = watch_udev(controller.clone(), tx.clone());
        log(format!("controller {}", controller.display()));
        let mut daemon = Daemon {
            conn: conn.clone(),
            controller,
            address,
            address_file,
            link: None,
            mirror: Mirror::default(),
            last_seq: None,
            next_connect: Instant::now(),
            replay_at: None,
            held: false,
        };
        // a hold an earlier run left behind
        hold_panel(false);
        let work = async {
            daemon.refresh().await;
            daemon.run(rx).await;
            Ok(())
        };
        udev_watch
            .or(watch_bluez(&conn, tx.clone()))
            .or(watch_bluez_owner(&conn, tx.clone()))
            .or(quit_on_signal(tx))
            .or(work)
            .await
    })
}
