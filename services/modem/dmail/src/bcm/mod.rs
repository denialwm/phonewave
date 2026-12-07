//! A Broadcom GNSS receiver of its own, beside the modem: the Pixel 6's
//! BCM47765, which the kernel gives as a GNSS device of type BRCM. Its
//! on-chip engine computes the fixes; dmail boots it, runs its session while
//! anyone wants location, and publishes its reports on `Location1` and the
//! NMEA socket, as for a modem's engine. Where such a receiver exists it
//! takes location over from the modem: the modem's lives never see a
//! location command, and their state changes leave `Location1` alone.
//!
//! The protocol's facts (framing, messages, the boot and session steps and
//! the position report's layout) come from the pixel6-mainline-nura port's
//! `bcm4776-gnssd` and its README (GPL; facts only, no code from it), which
//! found them in captures and in stock `lhd` and `gpsd`.

mod chip;
mod firmware;
mod link;
mod report;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use async_executor::LocalExecutor;
use async_io::Timer;
use futures_lite::future;

use crate::bus::{self, Bus, Command, Error, LocationProps};
use crate::location::Report;
use crate::nmea;
use chip::Chip;
use report::{Epoch, Signal, System};

/// One flush, and so one report, a second.
const INTERVAL: Duration = Duration::from_secs(1);
/// The session keeps running this long after the last client leaves, so a
/// client that comes back at once does not wait for a cold start.
const LINGER: Duration = Duration::from_secs(10);
/// A running receiver silent this long is started anew.
const WATCHDOG: Duration = Duration::from_secs(15);
/// After a failed start the next waits this long, doubling up to the most.
const RETRY: Duration = Duration::from_secs(2);
const RETRY_MOST: Duration = Duration::from_secs(60);

fn log(what: impl std::fmt::Display) {
    eprintln!("dmail: GNSS: {what}");
}

/// The device of the first GNSS receiver of type BRCM.
pub fn find() -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir("/sys/class/gnss")
        .ok()?
        .flatten()
        .filter(|e| {
            std::fs::read_to_string(e.path().join("type")).is_ok_and(|t| t.trim() == "BRCM")
        })
        .map(|e| Path::new("/dev").join(e.file_name()))
        .collect();
    found.sort();
    found.into_iter().next()
}

/// Runs the receiver at `path` and hands it every location command from
/// `commands`; gives the daemon the rest.
pub fn serve(
    ex: &LocalExecutor<'static>,
    path: PathBuf,
    bus: &Bus,
    feed: &nmea::Feed,
    commands: Receiver<Command>,
) -> Receiver<Command> {
    log(format!("receiver {}", path.display()));
    bus.take_location();
    let (rest_tx, rest) = async_channel::unbounded();
    let firmware = match firmware::find().map(|dir| firmware::load(&dir)) {
        Some(Ok(f)) => Some(Rc::new(f)),
        Some(Err(e)) => {
            log(format!("firmware: {e}"));
            None
        }
        None => {
            log(format!(
                "no firmware: {} and {} in no firmware/{}",
                firmware::SENSORHUB,
                firmware::ESW,
                firmware::SUBDIR
            ));
            None
        }
    };
    bus.update_chip_location(|p| {
        *p = LocationProps::with_state(if firmware.is_some() {
            "off"
        } else {
            "unavailable"
        });
    });
    let wanted = Rc::new(Cell::new(false));
    let (wake_tx, wake) = async_channel::bounded(1);
    if let Some(firmware) = firmware.clone() {
        let engine = Engine {
            path,
            firmware,
            bus: bus.clone(),
            feed: feed.clone(),
            wanted: wanted.clone(),
            wake,
        };
        ex.spawn(engine.run()).detach();
    }
    ex.spawn(async move {
        let mut names = BTreeSet::new();
        while let Ok(command) = commands.recv().await {
            match command {
                Command::LocationStart(name, reply) => {
                    let done = if firmware.is_some() {
                        names.insert(name);
                        Ok(())
                    } else {
                        Err(Error::NotSupported(
                            "the GNSS receiver's firmware is missing".into(),
                        ))
                    };
                    let _ = reply.try_send(done);
                }
                Command::LocationStop(name, reply) => {
                    names.remove(&name);
                    let _ = reply.try_send(Ok(()));
                }
                Command::NameLost(name) => {
                    names.remove(&name);
                }
                other => {
                    if rest_tx.send(other).await.is_err() {
                        return;
                    }
                }
            }
            if wanted.get() == names.is_empty() {
                wanted.set(!names.is_empty());
                let _ = wake_tx.try_send(());
            }
        }
    })
    .detach();
    rest
}

struct Engine {
    path: PathBuf,
    firmware: Rc<(firmware::SensorHub, Vec<firmware::Write>)>,
    bus: Bus,
    feed: nmea::Feed,
    wanted: Rc<Cell<bool>>,
    wake: Receiver<()>,
}

/// How a session ended.
enum End {
    /// Nobody wants location.
    Unwanted,
    Failed(String),
}

impl Engine {
    async fn run(self) {
        let mut retry = RETRY;
        loop {
            while !self.wanted.get() {
                if self.wake.recv().await.is_err() {
                    return;
                }
            }
            self.bus
                .update_chip_location(|p| *p = LocationProps::with_state("searching"));
            let (hub, esw) = &*self.firmware;
            let started = Instant::now();
            let chip = match Chip::start(&self.path, hub, esw).await {
                Ok(chip) => chip,
                Err(e) => {
                    log(format!("starting: {e}; again in {} s", retry.as_secs()));
                    // Closing the device puts the receiver in standby.
                    future::or(Timer::after(retry), async {
                        while self.wanted.get() && self.wake.recv().await.is_ok() {}
                        Instant::now()
                    })
                    .await;
                    retry = (retry * 2).min(RETRY_MOST);
                    if !self.wanted.get() {
                        self.off();
                    }
                    continue;
                }
            };
            retry = RETRY;
            log(format!(
                "session on after {:.1} s",
                started.elapsed().as_secs_f64()
            ));
            let mut session = Session { started, fixes: 0 };
            let mut chip = chip;
            match self.follow(&mut chip, &mut session).await {
                End::Unwanted => {
                    log(format!("session off, {} fixes", session.fixes));
                    chip.stop().await;
                    self.off();
                }
                End::Failed(e) => {
                    log(format!("{e}; starting anew ({} fixes)", session.fixes));
                }
            }
        }
    }

    fn off(&self) {
        self.bus
            .update_chip_location(|p| *p = LocationProps::with_state("off"));
    }

    /// Flushes every second and publishes the reports, until nobody has
    /// wanted location for `LINGER` or the receiver fails.
    async fn follow(&self, chip: &mut Chip, session: &mut Session) -> End {
        let mut next = Instant::now() + INTERVAL;
        let mut unwanted_since: Option<Instant> = None;
        loop {
            let woke = future::or(
                async { chip.pump_until(next).await.map(|()| false) },
                async {
                    let _ = self.wake.recv().await;
                    Ok(true)
                },
            )
            .await;
            let woke = match woke {
                Ok(woke) => woke,
                Err(e) => return End::Failed(e),
            };
            for data in chip.reports() {
                match report::parse(&data) {
                    Some(Some(epoch)) => self.publish(&epoch, session),
                    Some(None) => {}
                    None => log("an undecodable position report"),
                }
            }
            let now = Instant::now();
            if self.wanted.get() {
                unwanted_since = None;
            } else if now - *unwanted_since.get_or_insert(now) >= LINGER {
                return End::Unwanted;
            }
            if woke {
                continue;
            }
            if chip.heard.elapsed() >= WATCHDOG {
                return End::Failed("the receiver went quiet".into());
            }
            if let Err(e) = chip.flush().await {
                return End::Failed(e);
            }
            next += INTERVAL;
            if next < now {
                next = now + INTERVAL;
            }
        }
    }

    fn publish(&self, e: &Epoch, session: &mut Session) {
        let satellites: Vec<bus::Satellite> = e.signals.iter().filter_map(bus_satellite).collect();
        let mut heard: Vec<_> = e
            .signals
            .iter()
            .filter(|s| s.cn0 > 0)
            .map(|s| (s.system as u8, s.id))
            .collect();
        heard.sort_unstable();
        heard.dedup();
        let tracked = heard.len() as u32;

        let Some(report) = fix_report(e) else {
            self.bus.update_chip_location(|p| {
                p.satellites_tracked = tracked;
                p.satellites = satellites;
            });
            return;
        };
        if session.fixes == 0 {
            // No coordinates in the log.
            log(format!(
                "first fix after {:.1} s: ±{} m, {} satellites used of {tracked} heard",
                session.started.elapsed().as_secs_f64(),
                e.error,
                report.used,
            ));
        }
        session.fixes += 1;
        self.feed.send(&report);
        let fix = crate::daemon::bus_fix(&report);
        self.bus.update_chip_location(|p| {
            p.state = "fixed".into();
            if fix.is_some() {
                p.fix = fix;
            }
            p.satellites_used = report.used;
            p.satellites_tracked = tracked;
            p.satellites = satellites;
        });
    }
}

struct Session {
    started: Instant,
    fixes: u64,
}

/// A report with a position and its time, as the modem's engine gives one.
fn fix_report(e: &Epoch) -> Option<Report> {
    let (latitude, longitude) = e.position?;
    let time_ms = e.time_ms?;
    let narrow = |v: Option<f64>| v.map(|v| v as f32);
    let used = e.used.unwrap_or_else(|| {
        let mut used: Vec<_> = e
            .signals
            .iter()
            .filter(|s| s.used)
            .map(|s| (s.system as u8, s.id))
            .collect();
        used.sort_unstable();
        used.dedup();
        used.len() as u32
    });
    Some(Report {
        status: 0,
        latitude: Some(latitude),
        longitude: Some(longitude),
        // The receiver's own estimate; it says nothing of its confidence.
        accuracy: (e.error > 0).then_some(e.error as f32),
        altitude: narrow(e.altitude),
        altitude_msl: narrow(e.altitude.map(|a| a - e.geoid)),
        hdop: Some(e.hdop as f32),
        speed: narrow(e.speed),
        heading: narrow(e.track),
        time_ms: Some(time_ms),
        used,
        ..Report::default()
    })
}

const L1: f64 = 1_575.42e6;
const L5: f64 = 1_176.45e6;

/// A signal as Location1 lists it: numbered as receivers and Android do,
/// PRN within the constellation (SBAS 120–158) and GLONASS by slot.
fn bus_satellite(s: &Signal) -> Option<bus::Satellite> {
    let (system, number) = match s.system {
        System::Gps => ("gps", s.id.into()),
        System::Sbas => ("sbas", u16::from(s.id) + 119),
        System::Glonass => ("glonass", s.id.into()),
        System::Qzss => ("qzss", s.id.into()),
        System::Beidou => ("beidou", s.id.into()),
        System::Galileo => ("galileo", s.id.into()),
        System::Navic => ("navic", s.id.into()),
    };
    let (band, frequency) = match (s.system, s.band) {
        (System::Gps | System::Qzss, 0) => ("L1 C/A", Some(L1)),
        (System::Sbas, 0) => ("L1", Some(L1)),
        // Each GLONASS satellite has its own channel; the report does not
        // say which.
        (System::Glonass, 0) => ("G1", None),
        (System::Beidou, 0) => ("B1I", Some(1_561.098e6)),
        (System::Galileo, 0) => ("E1", Some(L1)),
        (System::Navic, 0) => ("L5", Some(L5)),
        (System::Gps | System::Qzss, 2) => ("L5", Some(L5)),
        (System::Galileo, 2) => ("E5a", Some(L5)),
        (System::Beidou, 2) => ("B2a", Some(L5)),
        _ => ("", None),
    };
    let heard = s.cn0 > 0;
    Some(bus::Satellite {
        system,
        number,
        band,
        frequency,
        cn0: heard.then_some(s.cn0.into()),
        elevation: s.sky.map(|(e, _)| e),
        azimuth: s.sky.map(|(_, a)| a),
        tracked: heard,
        used: s.used,
        ephemeris: false,
        almanac: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(system: System, id: u8, band: u8, cn0: u8, used: bool) -> Signal {
        Signal {
            system,
            id,
            used,
            band,
            cn0,
            sky: Some((10.0, 200.0)),
        }
    }

    #[test]
    fn names_satellites_as_android() {
        let s = bus_satellite(&signal(System::Sbas, 12, 0, 30, false)).unwrap();
        assert_eq!((s.system, s.number, s.band), ("sbas", 131, "L1"));
        let s = bus_satellite(&signal(System::Galileo, 7, 2, 0, false)).unwrap();
        assert_eq!(
            (s.band, s.frequency, s.cn0, s.tracked),
            ("E5a", Some(L5), None, false)
        );
        let s = bus_satellite(&signal(System::Glonass, 3, 0, 25, true)).unwrap();
        assert_eq!((s.band, s.frequency, s.used), ("G1", None, true));
    }

    #[test]
    fn a_fix_needs_position_and_time() {
        let mut e = Epoch {
            position: Some((1.0, 2.0)),
            altitude: Some(100.0),
            geoid: 30.0,
            error: 6,
            hdop: 1.5,
            signals: vec![
                signal(System::Gps, 3, 0, 40, true),
                signal(System::Gps, 3, 2, 35, true),
                signal(System::Galileo, 3, 0, 30, true),
            ],
            ..Epoch::default()
        };
        assert!(fix_report(&e).is_none());
        e.time_ms = Some(1_800_000_000_000);
        let r = fix_report(&e).unwrap();
        assert!(r.is_fix());
        assert_eq!(r.accuracy, Some(6.0));
        assert_eq!(r.altitude_msl, Some(70.0));
        // Without the record's count: satellites, not signals.
        assert_eq!(r.used, 2);
        e.used = Some(9);
        assert_eq!(fix_report(&e).unwrap().used, 9);
    }
}
