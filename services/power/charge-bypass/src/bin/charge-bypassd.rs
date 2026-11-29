//! The charging bypass daemon.
//!
//! It reads the battery and the charger, asks the engine whether the kernel
//! should hold the charge, and writes the answer. Clients speak to it on the
//! bus: see `org.chargebypass.Bypass1`.
//!
//! On a phone whose kernel cannot hold the charge it says why and exits
//! cleanly, so that systemd does not start it again.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use async_io::block_on;
use async_signal::{Signal, Signals};
use charge_bypass::apps::{self, Snapshot};
use charge_bypass::core::{Core, Reading};
use charge_bypass::mode::{self, Mode};
use charge_bypass::service::{self, Bypass, Shared, View, Wake};
use charge_bypass::settings::Settings;
use charge_bypass::sysfs::{self, Battery};
use charge_bypass::systemd::Systemd;
use charge_bypass::uevent;
use futures_lite::StreamExt;
use std::borrow::Cow;
use std::collections::HashMap;
use zbus::Connection;
use zbus::connection::Builder;

use zbus::fdo::Properties;
use zbus::names::InterfaceName;
use zbus::zvariant::Value;

/// How often to look while a charger is connected. The kernel's uevents
/// make the daemon react at once; this catches what they would miss, and
/// sees the programs and units that nothing announces. It costs nothing to a
/// battery that the charger powers.
const PLUGGED: Duration = Duration::from_secs(2);
/// How often to look without a charger, only without the kernel's uevents.
/// With them the daemon waits for the charger's: unplugged, nothing else can
/// change what it decides.
const UNPLUGGED: Duration = Duration::from_secs(5);

const USAGE: &str = "\
usage: charge-bypassd [options]

  --state-dir DIR   where the settings are kept (/var/lib/charge-bypass)
  --launchers DIR   a directory of desktop entries to choose apps from; given
                    again, adds another (/usr/share/applications and
                    /usr/local/share/applications). The launchers of each
                    user (HOME/.local/share/applications) come first.
  --homes DIR       where the home directories are (/home)

For tests on another root:

  --bus session     serve the session bus, not the system bus
  --no-polkit       do not ask polkit, with --bus session only
  --sysfs DIR       the power_supply directory (/sys/class/power_supply)
  --proc DIR        the proc filesystem (/proc)
  --drm DIR         the display connectors (/sys/class/drm)
";

struct Args {
    session: bool,
    polkit: bool,
    state_dir: PathBuf,
    launchers: Vec<PathBuf>,
    homes: PathBuf,
    sysfs: PathBuf,
    proc: PathBuf,
    drm: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        session: false,
        polkit: true,
        state_dir: PathBuf::from("/var/lib/charge-bypass"),
        launchers: Vec::new(),
        homes: PathBuf::from("/home"),
        sysfs: PathBuf::from(sysfs::POWER_SUPPLY),
        proc: PathBuf::from(apps::PROC),
        drm: PathBuf::from(mode::DRM),
    };
    let mut given = std::env::args().skip(1);
    while let Some(option) = given.next() {
        let mut value = |what: &str| given.next().ok_or(format!("{what} needs a value"));
        match option.as_str() {
            "--bus" => match value("--bus")?.as_str() {
                "session" => args.session = true,
                "system" => args.session = false,
                other => return Err(format!("no bus {other:?}: system or session")),
            },
            "--no-polkit" => args.polkit = false,
            "--state-dir" => args.state_dir = value("--state-dir")?.into(),
            "--launchers" => args.launchers.push(value("--launchers")?.into()),
            "--homes" => args.homes = value("--homes")?.into(),
            "--sysfs" => args.sysfs = value("--sysfs")?.into(),
            "--proc" => args.proc = value("--proc")?.into(),
            "--drm" => args.drm = value("--drm")?.into(),
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    if !args.polkit && !args.session {
        return Err("--no-polkit is only for --bus session".into());
    }
    if args.launchers.is_empty() {
        args.launchers = vec![
            "/usr/share/applications".into(),
            "/usr/local/share/applications".into(),
        ];
    }
    Ok(args)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            if message.is_empty() {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            eprintln!("charge-bypassd: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("charge-bypassd: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let battery = match sysfs::find(&args.sysfs) {
        Ok(battery) => battery,
        Err(unsupported) => {
            eprintln!("charge-bypassd: not running: {unsupported}");
            return Ok(());
        }
    };

    std::fs::create_dir_all(&args.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", args.state_dir.display()))?;
    let file = args.state_dir.join("settings.conf");
    let (settings, problems) =
        Settings::load(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    for problem in problems {
        eprintln!("charge-bypassd: {}: {problem}", file.display());
    }

    let (wake, woken) = mpsc::channel();
    let core = Core::new(settings, battery.floor());
    let shared = Arc::new(Shared {
        view: View::of(&core).into(),
        core: core.into(),
        wake: wake.clone(),
        file,
        launchers: args.launchers.clone(),
        homes: args.homes.clone(),
        polkit: args.polkit,
    });

    let mut signals = Signals::new([Signal::Term, Signal::Int])
        .map_err(|e| format!("cannot catch signals: {e}"))?;
    std::thread::spawn(move || {
        block_on(signals.next());
        let _ = wake.send(Wake::Stop);
    });

    let builder = if args.session {
        Builder::session()
    } else {
        Builder::system()
    };
    let connection = block_on(async {
        builder?
            .name(service::NAME)?
            .serve_at(
                service::PATH,
                Bypass {
                    shared: shared.clone(),
                },
            )?
            .build()
            .await
    })
    .map_err(|e| format!("cannot serve {} on the bus: {e}", service::NAME))?;

    watch_agents(&connection, shared.clone());
    let events = watch_uevents(shared.wake.clone());

    let systemd = match Systemd::connect() {
        Ok(systemd) => Some(systemd),
        Err(e) => {
            eprintln!("charge-bypassd: cannot reach systemd, units are not seen: {e}");
            None
        }
    };

    eprintln!(
        "charge-bypassd: holding {} (kernel floor {})",
        battery.name(),
        battery.floor(),
    );
    let mut daemon = Daemon {
        battery,
        sysfs: &args.sysfs,
        proc: &args.proc,
        drm: &args.drm,
        systemd,
        connection,
        shared,
        shown: None,
        complaint: None,
        events,
    };
    daemon.run(&woken);
    Ok(())
}

struct Daemon<'a> {
    battery: Battery,
    sysfs: &'a Path,
    proc: &'a Path,
    drm: &'a Path,
    systemd: Option<Systemd>,
    connection: Connection,
    shared: Arc<Shared>,
    /// What the clients were last told.
    shown: Option<View>,
    /// The last thing that went wrong, so that it is said once.
    complaint: Option<String>,
    /// The kernel's uevents wake the loop: it need not look on a timer.
    events: bool,
}

impl Daemon<'_> {
    fn run(&mut self, woken: &mpsc::Receiver<Wake>) {
        loop {
            let plugged = self.look();
            self.tell();
            let message = match self.wait(plugged) {
                Some(wait) => woken.recv_timeout(wait),
                None => woken
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match message {
                Ok(Wake::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Wake::Look) => {
                    while let Ok(message) = woken.try_recv() {
                        if matches!(message, Wake::Stop) {
                            self.release();
                            return;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        self.release();
    }

    /// How long to wait for news before looking anyway, or `None` to wait
    /// for it: a charger is looked at on a timer too, and without one the
    /// kernel's uevents are enough, when they can be heard.
    fn wait(&self, plugged: bool) -> Option<Duration> {
        match (plugged, self.events) {
            (true, _) => Some(PLUGGED),
            (false, false) => Some(UNPLUGGED),
            (false, true) => None,
        }
    }

    /// Lets the charge go, which is what a stopped daemon must leave.
    fn release(&self) {
        if let Err(e) = self.battery.set_hold(false) {
            eprintln!("charge-bypassd: cannot release the hold: {e}");
        } else {
            eprintln!("charge-bypassd: stopped, charging as usual");
        }
    }

    /// Reads, decides and writes. Says whether a charger is connected.
    fn look(&mut self) -> bool {
        let reading = match (sysfs::plugged(self.sysfs), self.battery.level()) {
            (Ok(plugged), Ok(level)) => Reading { plugged, level },
            (plugged, level) => {
                // Without a reading nothing is known, and charging is the
                // safe way to be wrong.
                let why = plugged.err().or(level.err()).map(|e| e.to_string());
                self.complain(&format!(
                    "cannot read the battery: {}",
                    why.unwrap_or_default()
                ));
                self.apply(false);
                return false;
            }
        };
        self.complaint = None;

        // Only a connected charger makes the mode matter.
        let mode = if reading.plugged {
            Mode::detect(self.drm)
        } else {
            self.shared.core().mode()
        };
        self.shared.core().set_mode(mode);

        let hold = {
            let (proc, systemd) = (self.proc, &self.systemd);
            let mut problem = None;
            let hold = self.shared.core().tick(reading, |rules| {
                let units = match (systemd, apps::unit_patterns(rules)) {
                    (_, patterns) if patterns.is_empty() => Vec::new(),
                    (Some(systemd), patterns) => {
                        systemd.active_units(&patterns).unwrap_or_else(|e| {
                            problem = Some(format!("cannot ask systemd for units: {e}"));
                            Vec::new()
                        })
                    }
                    (None, _) => Vec::new(),
                };
                let processes = if rules.iter().any(|r| !r.processes.is_empty()) {
                    apps::processes(proc)
                } else {
                    Vec::new()
                };
                Snapshot {
                    units,
                    processes,
                    ..Snapshot::default()
                }
            });
            if let Some(problem) = problem {
                self.complain(&problem);
            }
            hold
        };
        self.apply(hold);
        reading.plugged
    }

    /// Writes the hold when the kernel does not have it yet. The kernel
    /// lets it go itself at a plug event, so it is read every time.
    fn apply(&self, hold: bool) {
        match self.battery.held() {
            Ok(held) if held == hold => {}
            Ok(_) => match self.battery.set_hold(hold) {
                Ok(()) => eprintln!(
                    "charge-bypassd: {}",
                    if hold {
                        "holding the charge"
                    } else {
                        "charging as usual"
                    }
                ),
                Err(e) => eprintln!("charge-bypassd: cannot write the hold: {e}"),
            },
            Err(e) => eprintln!("charge-bypassd: cannot read the hold: {e}"),
        }
    }

    /// Tells the clients what changed, in one signal.
    fn tell(&mut self) {
        let now = self.shared.refresh();
        if self.shown.as_ref() == Some(&now) {
            return;
        }
        let changed = now.changed_since(self.shown.as_ref());
        self.shown = Some(now);
        let result = block_on(async {
            let object = self
                .connection
                .object_server()
                .interface::<_, Bypass>(service::PATH)
                .await?;
            let changed: HashMap<&str, Value<'_>> = changed
                .iter()
                .map(|(name, value)| (*name, Value::from(value.clone())))
                .collect();
            Properties::properties_changed(
                object.signal_emitter(),
                InterfaceName::from_static_str_unchecked(service::INTERFACE),
                changed,
                Cow::Borrowed(&[]),
            )
            .await
        });
        if let Err(e) = result {
            eprintln!("charge-bypassd: cannot tell the clients: {e}");
        }
    }

    fn complain(&mut self, message: &str) {
        if self.complaint.as_deref() != Some(message) {
            eprintln!("charge-bypassd: {message}");
            self.complaint = Some(message.to_string());
        }
    }
}

/// The windows that an agent reported go when the agent leaves the bus: the
/// bus says so when a name loses its owner.
fn watch_agents(connection: &Connection, shared: Arc<Shared>) {
    let bus = zbus::blocking::Connection::from(connection.clone());
    std::thread::spawn(move || {
        let left = zbus::blocking::fdo::DBusProxy::new(&bus)
            .and_then(|dbus| dbus.receive_name_owner_changed_with_args(&[(2, "")]));
        let left = match left {
            Ok(left) => left,
            Err(e) => {
                eprintln!("charge-bypassd: cannot follow the window agent: {e}");
                return;
            }
        };
        for signal in left {
            let Ok(args) = signal.args() else {
                continue;
            };
            let gone = shared.core().windows_owner() == Some(args.name().as_str());
            if gone {
                shared.core().clear_windows();
                shared.wake.send(Wake::Look).ok();
            }
        }
    });
}

/// Wakes the loop at each uevent of a power supply or a display connector.
/// Says whether the kernel's uevents can be heard; without them the loop
/// looks on a timer, as before.
fn watch_uevents(wake: mpsc::Sender<Wake>) -> bool {
    let listener = match uevent::Listener::open() {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!(
                "charge-bypassd: cannot hear the kernel's uevents, looking every few seconds: {e}"
            );
            return false;
        }
    };
    std::thread::spawn(move || {
        let mut buffer = vec![0; 8192];
        loop {
            match listener.next(&mut buffer) {
                // A burst lost to a full socket: something changed.
                Ok(0) => {}
                Ok(read) if uevent::matters(&buffer[..read]) => {}
                Ok(_) => continue,
                Err(e) => {
                    eprintln!("charge-bypassd: lost the kernel's uevents: {e}");
                    return;
                }
            }
            if wake.send(Wake::Look).is_err() {
                return;
            }
        }
    });
    true
}
