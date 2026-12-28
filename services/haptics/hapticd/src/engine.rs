use crate::{
    Config, DeviceInfo, PcmEffectConfig, Step,
    backend::{self, Device},
    validate_pattern,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Reply<T> = async_channel::Sender<Result<T, String>>;
pub enum Command {
    Play {
        owner: String,
        alive: Arc<AtomicBool>,
        device: String,
        steps: Vec<Step>,
        reply: Reply<u64>,
    },
    Cancel {
        owner: String,
        id: u64,
        reply: Reply<()>,
    },
    Disconnect(String),
    List(Reply<Vec<DeviceInfo>>),
    PlayEffect {
        owner: String,
        alive: Arc<AtomicBool>,
        device: String,
        effect: String,
        intensity: f64,
        reply: Reply<u64>,
    },
    Effects {
        device: String,
        reply: Reply<Vec<String>>,
    },
    Rescan(Reply<()>),
    /// A tagged actuator appeared after startup.
    Added(backend::Tagged),
    /// An input event node went away.
    Removed(PathBuf),
    Shutdown,
}

#[derive(Clone)]
pub struct Handle(pub mpsc::SyncSender<Command>);

impl Handle {
    pub fn send(&self, command: Command) -> Result<(), String> {
        self.0
            .try_send(command)
            .map_err(|_| "haptic worker is busy or unavailable".into())
    }
    pub async fn request<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> Result<T, String> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(make(tx))?;
        rx.recv()
            .await
            .map_err(|_| "haptic worker stopped".to_owned())?
    }
}

struct Effect {
    id: u64,
    owner: String,
    steps: Vec<Step>,
    index: usize,
    deadline: Instant,
    /// A stored waveform: it ends by itself, `deadline` only bounds its owner.
    waveform: bool,
}

/// How long a stored waveform's caller may still cancel it; stock click and
/// tick waveforms last tens of milliseconds.
const WAVEFORM_HOLD: Duration = Duration::from_secs(1);
pub struct Engine {
    devices: BTreeMap<String, Device>,
    effects: BTreeMap<String, Effect>,
    default_device: String,
    next_id: u64,
    /// `Config::effects`, for devices that appear later.
    stored: BTreeMap<String, String>,
    /// `Config::pcm_effects`, for devices that appear later.
    pcm_effects: BTreeMap<String, BTreeMap<String, PcmEffectConfig>>,
    /// `Config::min_duration_ms`, for devices that appear later.
    min_durations: BTreeMap<String, u32>,
}

impl Engine {
    pub fn new(devices: BTreeMap<String, Device>, default_device: String) -> Self {
        Self {
            devices,
            default_device,
            effects: BTreeMap::new(),
            next_id: 1,
            stored: BTreeMap::new(),
            pcm_effects: BTreeMap::new(),
            min_durations: BTreeMap::new(),
        }
    }
    fn play(
        &mut self,
        owner: String,
        device: String,
        mut steps: Vec<Step>,
        now: Instant,
    ) -> Result<u64, String> {
        validate_pattern(&steps)?;
        let selected = self.select(device)?;
        let device = self
            .devices
            .get_mut(&selected)
            .ok_or("haptic device is unavailable")?;
        if device.min_duration_ms > 0 {
            for step in &mut steps {
                if step.1 > 0.0 && step.0 < device.min_duration_ms {
                    step.0 = device.min_duration_ms;
                }
            }
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or("effect IDs exhausted")?;
        // A new effect replaces the previous effect on this actuator. Never
        // queue stale keyboard taps behind an alarm or another application's tap.
        self.effects.remove(&selected);
        if let Err(error) = device.backend.play(steps[0].0, steps[0].1) {
            let _ = device.backend.stop();
            return Err(error.to_string());
        }
        self.effects.insert(
            selected,
            Effect {
                id,
                owner,
                deadline: now + Duration::from_millis(steps[0].0.into()),
                steps,
                index: 0,
                waveform: false,
            },
        );
        Ok(id)
    }
    fn select(&self, device: String) -> Result<String, String> {
        if !device.is_empty() {
            Ok(device)
        } else if !self.default_device.is_empty() {
            Ok(self.default_device.clone())
        } else if self.devices.len() == 1 {
            Ok(self.devices.keys().next().unwrap().clone())
        } else {
            Err("no unambiguous default device; choose an ID".into())
        }
    }
    fn stored_effects(&self, device: String) -> Result<Vec<String>, String> {
        let selected = self.select(device)?;
        let device = self
            .devices
            .get(&selected)
            .ok_or("haptic device is unavailable")?;
        let names: BTreeSet<String> = device
            .effects
            .keys()
            .chain(device.pcm_effects.keys())
            .cloned()
            .collect();
        Ok(names.into_iter().collect())
    }
    fn play_effect(
        &mut self,
        owner: String,
        device: String,
        effect: &str,
        intensity: f64,
        now: Instant,
    ) -> Result<u64, String> {
        if !intensity.is_finite() || !(0.0..=1.0).contains(&intensity) {
            return Err("intensity must be finite, within 0..=1".into());
        }
        let selected = self.select(device)?;
        let device = self
            .devices
            .get_mut(&selected)
            .ok_or("haptic device is unavailable")?;
        // Prefer loaded PCM waveforms over stored wavetable entries of the same name.
        if let Some(pcm) = device.pcm_effects.get(effect).cloned() {
            let id = self.next_id;
            self.next_id = self.next_id.checked_add(1).ok_or("effect IDs exhausted")?;
            self.effects.remove(&selected);
            if let Err(error) = device.backend.play_pcm(
                pcm.play_rate,
                pcm.vmax_mv,
                &pcm.samples,
                intensity * pcm.scale,
            ) {
                let _ = device.backend.stop();
                return Err(error.to_string());
            }
            let hold = WAVEFORM_HOLD.max(pcm.duration() + Duration::from_millis(250));
            self.effects.insert(
                selected,
                Effect {
                    id,
                    owner,
                    steps: Vec::new(),
                    index: 0,
                    deadline: now + hold,
                    waveform: true,
                },
            );
            return Ok(id);
        }
        // Clients fall back to their own pattern where a device lacks it.
        let waveform = *device
            .effects
            .get(effect)
            .ok_or("effect is not stored by this device")?;
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or("effect IDs exhausted")?;
        self.effects.remove(&selected);
        if let Err(error) = device
            .backend
            .play_waveform(waveform.index, intensity * waveform.scale)
        {
            let _ = device.backend.stop();
            return Err(error.to_string());
        }
        self.effects.insert(
            selected,
            Effect {
                id,
                owner,
                steps: Vec::new(),
                index: 0,
                deadline: now + WAVEFORM_HOLD,
                waveform: true,
            },
        );
        Ok(id)
    }
    fn cancel(&mut self, owner: &str, id: u64) -> Result<(), String> {
        let selected = self.effects.iter().find(|(_, effect)| effect.id == id);
        if let Some((device, effect)) = selected {
            if effect.owner != owner {
                return Err("effect belongs to another D-Bus connection".into());
            }
            let device = device.clone();
            self.effects.remove(&device);
            self.devices
                .get_mut(&device)
                .unwrap()
                .backend
                .stop()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn disconnect(&mut self, owner: &str) {
        let ids: Vec<_> = self
            .effects
            .values()
            .filter(|e| e.owner == owner)
            .map(|e| e.id)
            .collect();
        for id in ids {
            if let Err(error) = self.cancel(owner, id) {
                eprintln!("hapticd: cancellation: {error}");
            }
        }
    }
    fn add(&mut self, found: backend::Tagged) {
        // Startup discovery or a rescan may already hold it.
        if self.devices.contains_key(&found.id)
            || self.devices.values().any(|d| d.node == found.node)
        {
            return;
        }
        match backend::open_tagged(
            &found,
            self.stored.get(&found.id),
            self.pcm_effects.get(&found.id),
            self.min_durations.get(&found.id).copied().unwrap_or(0),
        ) {
            Ok(device) => {
                eprintln!("hapticd: {} added", found.id);
                self.devices.insert(found.id, device);
            }
            Err(error) => eprintln!("hapticd: {}: {error}", found.id),
        }
    }
    fn remove(&mut self, node: &Path) {
        let Some(id) = self
            .devices
            .iter()
            .find(|(_, d)| d.tagged && d.node == node)
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        // The node is gone: its effect cannot be stopped, only forgotten.
        self.effects.remove(&id);
        self.devices.remove(&id);
        eprintln!("hapticd: {id} removed");
    }
    fn tick(&mut self, now: Instant) {
        let due: Vec<_> = self
            .effects
            .iter()
            .filter(|(_, e)| e.deadline <= now)
            .map(|(d, _)| d.clone())
            .collect();
        for id in due {
            let mut effect = self.effects.remove(&id).unwrap();
            if effect.waveform {
                continue;
            }
            let device = self.devices.get_mut(&id).unwrap();
            effect.index += 1;
            // Skip elapsed steps after a scheduler stall rather than replaying
            // stale feedback or stretching the requested pattern indefinitely.
            while effect.index < effect.steps.len() {
                effect.deadline += Duration::from_millis(effect.steps[effect.index].0.into());
                if effect.deadline > now {
                    break;
                }
                effect.index += 1;
            }
            let result = if effect.index == effect.steps.len() {
                device.backend.stop()
            } else {
                let remaining = effect.deadline.duration_since(now).as_millis().max(1) as u32;
                device.backend.play(remaining, effect.steps[effect.index].1)
            };
            if let Err(error) = result {
                let _ = device.backend.stop();
                eprintln!("hapticd: {id}: {error}");
            } else if effect.index < effect.steps.len() {
                self.effects.insert(id, effect);
            }
        }
    }
    fn stop_all(&mut self) {
        for id in self.effects.keys() {
            let _ = self.devices.get_mut(id).unwrap().backend.stop();
        }
        self.effects.clear();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_all();
    }
}

pub fn spawn(config: Config) -> Result<(Handle, thread::JoinHandle<()>), String> {
    let (tx, rx) = mpsc::sync_channel(64);
    // Listen before the first scan, so an actuator whose driver is still
    // probing (one loading DSP firmware, say) is not missed in between. The
    // socket cannot move between threads, so its thread opens it.
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let hotplug = tx.clone();
    thread::Builder::new()
        .name("haptic-hotplug".into())
        .spawn(move || {
            let socket = udev::MonitorBuilder::new()
                .and_then(|b| b.match_subsystem("input"))
                .and_then(|b| b.listen());
            match socket {
                Ok(socket) => {
                    let _ = ready_tx.send(());
                    watch(&socket, &hotplug);
                }
                Err(error) => {
                    eprintln!("hapticd: no hotplug: {error}");
                    let _ = ready_tx.send(());
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let _ = ready_rx.recv();
    let devices = backend::discover(&config).map_err(|e| e.to_string())?;
    eprintln!("hapticd: {} actuator(s) available", devices.len());
    let mut engine = Engine::new(devices, config.default_device.clone());
    engine.stored = config.effects.clone();
    engine.pcm_effects = config.pcm_effects.clone();
    engine.min_durations = config.min_duration_ms.clone();
    let worker = thread::Builder::new()
        .name("haptic-output".into())
        .spawn(move || {
            loop {
                engine.tick(Instant::now());
                let deadline = engine.effects.values().map(|e| e.deadline).min();
                let command = match deadline {
                    Some(deadline) => {
                        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                            Ok(command) => command,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        }
                    }
                    None => match rx.recv() {
                        Ok(command) => command,
                        Err(_) => break,
                    },
                };
                match command {
                    Command::Play {
                        owner,
                        alive,
                        device,
                        steps,
                        reply,
                    } => {
                        let result = if alive.load(Ordering::Acquire) {
                            engine.play(owner, device, steps, Instant::now())
                        } else {
                            Err("caller disconnected before playback".into())
                        };
                        let _ = reply.try_send(result);
                    }
                    Command::PlayEffect {
                        owner,
                        alive,
                        device,
                        effect,
                        intensity,
                        reply,
                    } => {
                        let result = if alive.load(Ordering::Acquire) {
                            engine.play_effect(owner, device, &effect, intensity, Instant::now())
                        } else {
                            Err("caller disconnected before playback".into())
                        };
                        let _ = reply.try_send(result);
                    }
                    Command::Effects { device, reply } => {
                        let _ = reply.try_send(engine.stored_effects(device));
                    }
                    Command::Cancel { owner, id, reply } => {
                        let _ = reply.try_send(engine.cancel(&owner, id));
                    }
                    Command::Disconnect(owner) => engine.disconnect(&owner),
                    Command::List(reply) => {
                        let _ = reply.try_send(Ok(engine
                            .devices
                            .values()
                            .map(|d| d.info.clone())
                            .collect()));
                    }
                    Command::Rescan(reply) => {
                        let result = if engine.effects.is_empty() {
                            backend::discover(&config)
                                .map(|devices| {
                                    engine.devices = devices;
                                    engine.stored = config.effects.clone();
                                    engine.pcm_effects = config.pcm_effects.clone();
                                    engine.min_durations = config.min_duration_ms.clone();
                                })
                                .map_err(|e| e.to_string())
                        } else {
                            Err("cannot rescan while effects are active".into())
                        };
                        let _ = reply.try_send(result);
                    }
                    Command::Added(found) => engine.add(found),
                    Command::Removed(node) => engine.remove(&node),
                    Command::Shutdown => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((Handle(tx), worker))
}

/// Forwards tagged input arrivals and node removals until the engine stops.
fn watch(socket: &udev::MonitorSocket, tx: &mpsc::SyncSender<Command>) {
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd, owned by this frame, for the call.
        if unsafe { libc::poll(&mut fd, 1, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("hapticd: hotplug stopped: {error}");
            return;
        }
        for event in socket.iter() {
            let command = match event.event_type() {
                udev::EventType::Add => backend::tagged(&event).map(Command::Added),
                udev::EventType::Remove => event.devnode().map(|n| Command::Removed(n.into())),
                _ => None,
            };
            if let Some(command) = command {
                if tx.send(command).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use std::{
        io,
        sync::{Arc, Mutex},
    };
    type PcmCall = (u8, u16, Vec<i8>, f64);
    struct Recorder {
        log: Arc<Mutex<Vec<Step>>>,
        pcm: Arc<Mutex<Vec<PcmCall>>>,
    }
    impl Backend for Recorder {
        fn play(&mut self, ms: u32, strength: f64) -> io::Result<()> {
            self.log.lock().unwrap().push((ms, strength));
            Ok(())
        }
        // Recorded as (index + 1000, intensity).
        fn play_waveform(&mut self, index: u16, strength: f64) -> io::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push((1000 + u32::from(index), strength));
            Ok(())
        }
        fn play_pcm(
            &mut self,
            play_rate: u8,
            vmax_mv: u16,
            samples: &[i8],
            intensity: f64,
        ) -> io::Result<()> {
            self.pcm
                .lock()
                .unwrap()
                .push((play_rate, vmax_mv, samples.to_vec(), intensity));
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            self.log.lock().unwrap().push((0, 0.0));
            Ok(())
        }
    }
    fn fixture() -> (Engine, Arc<Mutex<Vec<Step>>>) {
        let log = Arc::new(Mutex::new(vec![]));
        let pcm = Arc::new(Mutex::new(vec![]));
        let device = Device {
            info: DeviceInfo {
                id: "builtin".into(),
                name: "test".into(),
                backend: "test".into(),
                intensity: true,
            },
            backend: Box::new(Recorder {
                log: log.clone(),
                pcm,
            }),
            node: "/dev/input/event9".into(),
            tagged: true,
            effects: crate::parse_effects("click=2@0.5 tick=9").unwrap(),
            pcm_effects: BTreeMap::new(),
            min_duration_ms: 0,
        };
        (
            Engine::new(BTreeMap::from([("builtin".into(), device)]), String::new()),
            log,
        )
    }
    #[test]
    fn pattern_pauses_finishes_and_does_not_replay_late_steps() {
        let (mut engine, log) = fixture();
        let now = Instant::now();
        engine
            .play(
                ":1.1".into(),
                "".into(),
                vec![(10, 0.5), (20, 0.0), (10, 1.0)],
                now,
            )
            .unwrap();
        engine.tick(now + Duration::from_millis(10));
        engine.tick(now + Duration::from_millis(35));
        engine.tick(now + Duration::from_millis(40));
        assert_eq!(
            *log.lock().unwrap(),
            vec![(10, 0.5), (20, 0.0), (5, 1.0), (0, 0.0)]
        );
        assert!(engine.effects.is_empty());
    }
    #[test]
    fn ownership_replacement_and_disconnect_are_independent() {
        let (mut engine, log) = fixture();
        let now = Instant::now();
        let first = engine
            .play(":1.1".into(), "".into(), vec![(100, 0.5)], now)
            .unwrap();
        assert!(engine.cancel(":1.2", first).is_err());
        let second = engine
            .play(":1.2".into(), "".into(), vec![(20, 1.0)], now)
            .unwrap();
        assert_ne!(first, second);
        engine.disconnect(":1.1");
        assert_eq!(engine.effects.len(), 1);
        engine.disconnect(":1.2");
        assert!(engine.effects.is_empty());
        assert_eq!(log.lock().unwrap().last(), Some(&(0, 0.0)));
    }
    #[test]
    fn invalid_request_does_not_cancel_existing_effect() {
        let (mut engine, _) = fixture();
        let now = Instant::now();
        engine
            .play(":1.1".into(), "".into(), vec![(100, 1.0)], now)
            .unwrap();
        assert!(
            engine
                .play(":1.2".into(), "".into(), vec![(0, 1.0)], now)
                .is_err()
        );
        assert_eq!(engine.effects.len(), 1);
        engine.tick(now + Duration::from_secs(1));
        assert!(engine.effects.is_empty());
    }
    #[test]
    fn hotplug_removes_only_its_node_and_skips_known_devices() {
        let (mut engine, _) = fixture();
        let now = Instant::now();
        engine
            .play(":1.1".into(), "".into(), vec![(100, 1.0)], now)
            .unwrap();
        // Already held under this ID or node: never reopened.
        engine.add(backend::Tagged {
            id: "builtin".into(),
            node: "/dev/input/event3".into(),
        });
        engine.add(backend::Tagged {
            id: "other".into(),
            node: "/dev/input/event9".into(),
        });
        assert_eq!(engine.devices.len(), 1);
        engine.remove(Path::new("/dev/input/event3"));
        assert_eq!(engine.devices.len(), 1);
        engine.remove(Path::new("/dev/input/event9"));
        assert!(engine.devices.is_empty());
        assert!(engine.effects.is_empty());
    }
    #[test]
    fn stored_effects_scale_end_by_themselves_and_reject_unknown_names() {
        let (mut engine, log) = fixture();
        let now = Instant::now();
        assert_eq!(engine.stored_effects("".into()).unwrap(), ["click", "tick"]);
        engine
            .play_effect(":1.1".into(), "".into(), "click", 0.8, now)
            .unwrap();
        assert!(
            engine
                .play_effect(":1.1".into(), "".into(), "thud", 1.0, now)
                .is_err()
        );
        assert!(
            engine
                .play_effect(":1.1".into(), "".into(), "click", 1.5, now)
                .is_err()
        );
        // Neither error replaced the click; its end stops nothing.
        assert_eq!(engine.effects.len(), 1);
        engine.tick(now + WAVEFORM_HOLD);
        assert!(engine.effects.is_empty());
        assert_eq!(*log.lock().unwrap(), vec![(1002, 0.4)]);
        // A pattern after it plays as before.
        engine
            .play(":1.1".into(), "".into(), vec![(10, 1.0)], now)
            .unwrap();
        engine.tick(now + Duration::from_millis(10));
        assert_eq!(log.lock().unwrap()[1..], [(10, 1.0), (0, 0.0)]);
    }
    #[test]
    fn pcm_effects_take_precedence_merge_list_and_extend_deadline() {
        let log = Arc::new(Mutex::new(vec![]));
        let pcm_log = Arc::new(Mutex::new(vec![]));
        let short_pcm = crate::PcmWaveform {
            play_rate: 10,
            rate_hz: 24_000,
            vmax_mv: 1800,
            scale: 0.5,
            samples: vec![60, -60, 0],
        };
        let long_pcm = crate::PcmWaveform {
            play_rate: 10,
            rate_hz: 24_000,
            vmax_mv: 0,
            scale: 1.0,
            samples: vec![50; crate::MAX_PCM_SAMPLES], // 2.0 s
        };
        let device = Device {
            info: DeviceInfo {
                id: "builtin".into(),
                name: "test".into(),
                backend: "test".into(),
                intensity: true,
            },
            backend: Box::new(Recorder {
                log: log.clone(),
                pcm: pcm_log.clone(),
            }),
            node: "/dev/input/event9".into(),
            tagged: true,
            effects: crate::parse_effects("click=2@0.5 tick=9").unwrap(),
            pcm_effects: BTreeMap::from([("click".into(), short_pcm), ("long".into(), long_pcm)]),
            min_duration_ms: 0,
        };
        let mut engine = Engine::new(BTreeMap::from([("builtin".into(), device)]), String::new());
        let now = Instant::now();

        // Union is deduplicated and sorted.
        assert_eq!(
            engine.stored_effects("".into()).unwrap(),
            vec!["click", "long", "tick"]
        );

        // Same-named PCM overrides stored waveform index 2.
        engine
            .play_effect(":1.1".into(), "".into(), "click", 0.8, now)
            .unwrap();
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(
            *pcm_log.lock().unwrap(),
            vec![(10, 1800, vec![60, -60, 0], 0.4)]
        );
        // Short PCM keeps the 1 s WAVEFORM_HOLD deadline.
        engine.tick(now + WAVEFORM_HOLD - Duration::from_millis(1));
        assert_eq!(engine.effects.len(), 1);
        engine.tick(now + WAVEFORM_HOLD);
        assert!(engine.effects.is_empty());
        assert!(log.lock().unwrap().is_empty());

        // Long 2 s PCM extends deadline to duration + 250 ms.
        engine
            .play_effect(":1.1".into(), "".into(), "long", 1.0, now)
            .unwrap();
        engine.tick(now + WAVEFORM_HOLD);
        assert_eq!(engine.effects.len(), 1);
        engine.tick(now + Duration::from_millis(2249));
        assert_eq!(engine.effects.len(), 1);
        engine.tick(now + Duration::from_millis(2250));
        assert!(engine.effects.is_empty());
        assert!(log.lock().unwrap().is_empty());

        // Stored-only effect still uses play_waveform.
        engine
            .play_effect(":1.1".into(), "".into(), "tick", 0.6, now)
            .unwrap();
        assert_eq!(*log.lock().unwrap(), vec![(1009, 0.6)]);

        // Invalid intensity leaves the running effect untouched.
        assert!(
            engine
                .play_effect(":1.2".into(), "".into(), "click", f64::NAN, now)
                .is_err()
        );
        assert_eq!(engine.effects.len(), 1);
    }
    #[test]
    fn spawn_keeps_pcm_effects_for_hotplug_and_rescan() {
        let mut config = Config::default();
        config.pcm_effects.insert(
            "missing-hotplug".into(),
            BTreeMap::from([(
                "click".into(),
                PcmEffectConfig {
                    path: PathBuf::from("/nonexistent/click.bin"),
                    rate_hz: 24_000,
                    vmax_mv: 1800,
                    scale: 1.0,
                },
            )]),
        );
        let (handle, worker) = spawn(config).unwrap();
        let (tx, rx) = async_channel::bounded(1);
        handle.send(Command::Rescan(tx)).unwrap();
        assert!(futures_lite::future::block_on(rx.recv()).unwrap().is_ok());
        handle.send(Command::Shutdown).unwrap();
        worker.join().unwrap();
    }
}
