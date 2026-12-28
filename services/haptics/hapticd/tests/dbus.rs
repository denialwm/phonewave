//! Real private D-Bus transport and file-backed hardware contract; no motor.
use hapticd::{BUS_NAME, DeviceInfo, INTERFACE, OBJECT_PATH};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use zbus::blocking::{Connection, Proxy, connection::Builder};

struct Fixture {
    daemon: Child,
    bus: Child,
    root: PathBuf,
    address: String,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("hapticd-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for file in ["duration", "activate", "gain"] {
            fs::write(root.join(file), "0\n").unwrap();
        }
        let config = root.join("config.json");
        fs::write(&config, serde_json::json!({"devices":[{"id":"test", "backend":"sysfs", "path":root, "gain":"gain", "gain_max":128}]}).to_string()).unwrap();
        let mut bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is required for integration tests");
        let mut address = String::new();
        BufReader::new(bus.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_string();
        let daemon = Command::new(env!("CARGO_BIN_EXE_hapticd"))
            .args(["--session", "--config"])
            .arg(&config)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .spawn()
            .unwrap();
        let fixture = Self {
            daemon,
            bus,
            root,
            address,
        };
        let connection = fixture.connect();
        let bus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !bus.name_has_owner(BUS_NAME.try_into().unwrap()).unwrap() {
            assert!(Instant::now() < deadline, "service did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        fixture
    }
    fn connect(&self) -> Connection {
        Builder::address(self.address.as_str())
            .unwrap()
            .method_timeout(Duration::from_secs(2))
            .build()
            .unwrap()
    }
    fn wait_value(&self, name: &str, value: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs::read_to_string(self.root.join(name)).unwrap() != value {
            assert!(Instant::now() < deadline, "{name} did not become {value}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: signal only the child process owned by this fixture.
        unsafe {
            libc::kill(self.daemon.id() as i32, libc::SIGTERM);
        }
        let _ = self.daemon.wait();
        let _ = self.bus.kill();
        let _ = self.bus.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn proxy(connection: &Connection) -> Proxy<'_> {
    Proxy::new(connection, BUS_NAME, OBJECT_PATH, INTERFACE).unwrap()
}

#[test]
fn dbus_controls_gain_duration_patterns_and_client_lifetime() {
    let fixture = Fixture::new();
    let first = fixture.connect();
    let second = fixture.connect();
    let p1 = proxy(&first);
    let p2 = proxy(&second);
    let devices: Vec<DeviceInfo> = p1.call("ListDevices", &()).unwrap();
    assert_eq!(devices.len(), 1);
    assert!(devices[0].intensity);
    let id: u64 = p1.call("Vibrate", &("", 1000u32, 0.5f64)).unwrap();
    fixture.wait_value("gain", "64\n");
    fixture.wait_value("duration", "1000\n");
    fixture.wait_value("activate", "1\n");
    assert!(p2.call::<_, _, ()>("Cancel", &(id,)).is_err());
    assert!(
        p1.call::<_, _, u64>("Vibrate", &("", 0u32, 1.0f64))
            .is_err()
    );
    assert!(
        p1.call::<_, _, u64>("Vibrate", &("", 1u32, f64::NAN))
            .is_err()
    );
    assert!(
        p1.call::<_, _, u64>("Vibrate", &("missing", 10u32, 1.0f64))
            .is_err()
    );
    p1.call::<_, _, ()>("Cancel", &(id,)).unwrap();
    fixture.wait_value("activate", "0\n");

    let _: u64 = p1
        .call(
            "PlayPattern",
            &("test", vec![(20u32, 0.25f64), (50, 0.0), (20, 1.0)]),
        )
        .unwrap();
    fixture.wait_value("gain", "32\n");
    fixture.wait_value("gain", "128\n");
    fixture.wait_value("activate", "0\n");
    p1.call::<_, _, ()>("Rescan", &()).unwrap();

    let _: u64 = p1.call("Vibrate", &("", 1000u32, 0.75f64)).unwrap();
    fixture.wait_value("activate", "1\n");
    drop(p1);
    first.close().unwrap();
    fixture.wait_value("activate", "0\n");

    // A missing attribute causes a D-Bus error and does not kill the daemon.
    fs::remove_file(fixture.root.join("gain")).unwrap();
    fs::create_dir(fixture.root.join("gain")).unwrap();
    assert!(
        p2.call::<_, _, u64>("Vibrate", &("", 10u32, 1.0f64))
            .is_err()
    );
    let _: Vec<DeviceInfo> = p2.call("ListDevices", &()).unwrap();
    fixture.wait_value("activate", "0\n");
}

#[test]
fn dbus_lists_and_plays_pcm_effects_and_skips_missing() {
    use futures_lite::future;
    use hapticd::{
        Config, PcmEffectConfig,
        engine::Handle,
        load_pcm_waveform,
        service::{Owners, Service},
    };
    use std::{
        sync::{Arc, Mutex, mpsc},
        thread,
    };

    let dir = std::env::temp_dir().join(format!("hapticd-dbus-pcm-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let click_path = dir.join("click.bin");
    fs::write(&click_path, [0u8, 0, 80, 176, 0, 0, 0, 0, 0, 0]).unwrap();

    let click = load_pcm_waveform(
        "click",
        &PcmEffectConfig {
            path: click_path,
            rate_hz: 24_000,
            vmax_mv: 1800,
            scale: 0.5,
        },
    )
    .unwrap();
    let missing = load_pcm_waveform(
        "missing",
        &PcmEffectConfig {
            path: dir.join("missing.bin"),
            rate_hz: 24_000,
            vmax_mv: 1800,
            scale: 1.0,
        },
    );
    assert!(missing.is_err());

    let mut bus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon is required for integration tests");
    let mut address = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let address = address.trim().to_string();

    let played = Arc::new(Mutex::new(Vec::<(u8, u16, Vec<i8>, f64)>::new()));
    let played_ref = played.clone();
    let (tx, rx) = mpsc::sync_channel::<hapticd::engine::Command>(16);
    let worker = thread::spawn(move || {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                hapticd::engine::Command::Effects { reply, .. } => {
                    let _ = reply.try_send(Ok(vec!["click".into()]));
                }
                hapticd::engine::Command::PlayEffect {
                    effect,
                    intensity,
                    reply,
                    ..
                } => {
                    if effect == "click" {
                        played_ref.lock().unwrap().push((
                            click.play_rate,
                            click.vmax_mv,
                            click.samples.clone(),
                            intensity * click.scale,
                        ));
                        let _ = reply.try_send(Ok(42));
                    } else {
                        let _ = reply.try_send(Err("effect is not stored by this device".into()));
                    }
                }
                hapticd::engine::Command::Shutdown => break,
                _ => {}
            }
        }
    });

    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
    let addr_srv = address.clone();
    let handle = Handle(tx.clone());
    let server = thread::spawn(move || {
        future::block_on(async move {
            let conn = zbus::connection::Builder::address(addr_srv.as_str())
                .unwrap()
                .serve_at(
                    OBJECT_PATH,
                    Service {
                        worker: handle,
                        config: Config::default(),
                        session: true,
                        owners: Owners::default(),
                    },
                )
                .unwrap()
                .build()
                .await
                .unwrap();
            conn.request_name(BUS_NAME).await.unwrap();
            let _ = ready_tx.send(());
            let _ = stop_rx.recv().await;
            let _ = conn.close().await;
        });
    });
    ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();

    let client = Builder::address(address.as_str())
        .unwrap()
        .method_timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let p = proxy(&client);
    let effects: Vec<String> = p.call("ListEffects", &("",)).unwrap();
    assert_eq!(effects, vec!["click"]);
    let id: u64 = p.call("PlayEffect", &("", "click", 0.8f64)).unwrap();
    assert_eq!(id, 42);
    assert!(
        p.call::<_, _, u64>("PlayEffect", &("", "missing", 1.0f64))
            .is_err()
    );
    assert!(
        p.call::<_, _, u64>("PlayEffect", &("", "click", 1.5f64))
            .is_err()
    );
    let records = played.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, 10);
    assert_eq!(records[0].1, 1800);
    assert_eq!(records[0].2, vec![80, -80, 0, 0, 0, 0]);
    assert!((records[0].3 - 0.4).abs() < 1e-9);
    drop(records);

    let _ = stop_tx.try_send(());
    let _ = tx.send(hapticd::engine::Command::Shutdown);
    let _ = server.join();
    let _ = worker.join();
    let _ = bus.kill();
    let _ = bus.wait();
    let _ = fs::remove_dir_all(&dir);
}
