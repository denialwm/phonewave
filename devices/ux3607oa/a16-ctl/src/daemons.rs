use std::f64::consts::PI;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::sys::{
    find_platform_profile_dir, glob_dir, notify_desktop, read_text, run_capture, set_profile,
    PROF_STATE,
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sig(_sig: i32) {
    STOP.store(true, Ordering::SeqCst);
}

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

fn install_sig_handlers() {
    unsafe {
        signal(2, handle_sig);  // SIGINT
        signal(15, handle_sig); // SIGTERM
    }
}

// ==================== Hotkeys Daemon ====================

const EV_KEY: u16 = 1;
const KEY_PROG1: u16 = 148;          // MyASUS key (F12)
const KEY_PROG2: u16 = 149;          // ASUS programmable / Fn+C
const KEY_F21: u16 = 191;            // Touchpad toggle (F6)
const KEY_PROG4: u16 = 203;          // Fan / Power profile key (Fn+F)
const KEY_CAMERA: u16 = 212;         // Camera key (F10)
const KEY_KBDILLUMTOGGLE: u16 = 228; // Keyboard backlight cycle (F7)
const KEY_KBDILLUMDOWN: u16 = 229;
const KEY_KBDILLUMUP: u16 = 230;
const KEY_DISPLAY_OFF: u16 = 245;    // Display off toggle (F8)
const KEY_MICMUTE: u16 = 248;        // Microphone mute (F9)

const PROFILE_KEYS: [u16; 2] = [KEY_PROG2, KEY_PROG4];
const CYCLE: [&str; 5] = ["low-power", "quiet", "balanced", "performance", "max-power"];
const KBD_LED_DIR: &str = "/sys/class/leds/asus::kbd_backlight";
const MIC_LED_PATH: &str = "/sys/class/leds/platform::micmute/brightness";
const BACKLIGHT_PATH: &str = "/sys/class/backlight/dp_aux_backlight/brightness";

fn find_kbd_event() -> Option<PathBuf> {
    for d in glob_dir("/sys/class/input", "event") {
        if let Some(name) = read_text(d.join("device/name")) {
            if name.contains("0B05:4B42") {
                let ev = d.file_name()?.to_string_lossy().to_string();
                return Some(PathBuf::from(format!("/dev/input/{}", ev)));
            }
        }
    }
    None
}

fn current_mode() -> String {
    let prof_path = find_platform_profile_dir().join("profile");
    for p in [PathBuf::from(PROF_STATE), prof_path] {
        if let Some(v) = read_text(&p) {
            if CYCLE.contains(&v.as_str()) {
                return v;
            }
        }
    }
    "balanced".to_string()
}

fn run_user_wpctl(args: &[&str]) -> Option<String> {
    if !Path::new("/run/user/1000").exists() {
        return None;
    }
    let out = Command::new("/usr/bin/wpctl")
        .args(args)
        .uid(1000)
        .gid(1000)
        .env("XDG_RUNTIME_DIR", "/run/user/1000")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn sync_micmute_led() -> Option<bool> {
    let out = run_user_wpctl(&["get-volume", "@DEFAULT_AUDIO_SOURCE@"])?;
    let muted = out.contains("[MUTED]");
    let _ = fs::write(MIC_LED_PATH, if muted { "1\n" } else { "0\n" });
    Some(muted)
}

fn handle_micmute() {
    let _ = run_user_wpctl(&["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"]);
    if let Some(muted) = sync_micmute_led() {
        println!("a16-hotkeys: mic {}", if muted { "muted" } else { "unmuted" });
        notify_desktop(
            if muted { "Microphone: Muted" } else { "Microphone: Unmuted" },
            "Toggled via hotkey",
        );
    }
}

fn handle_kbd_backlight(delta: i32, cycle: bool) {
    let max_b = read_text(Path::new(KBD_LED_DIR).join("max_brightness"))
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(3)
        .max(1);
    let cur_b = read_text(Path::new(KBD_LED_DIR).join("brightness"))
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    let nxt = if cycle {
        (cur_b + 1) % (max_b + 1)
    } else {
        (cur_b + delta).clamp(0, max_b)
    };
    if fs::write(Path::new(KBD_LED_DIR).join("brightness"), format!("{}\n", nxt)).is_ok() {
        let label = match nxt {
            0 => "Off",
            1 => "Low",
            2 => "Medium",
            _ => "High",
        };
        println!("a16-hotkeys: kbd backlight {} -> {}", cur_b, nxt);
        notify_desktop(&format!("Keyboard Backlight: {}", label), &format!("Level {}/{}", nxt, max_b));
    }
}

fn handle_touchpad_toggle() {
    let mut devs = Vec::new();
    for d in glob_dir("/sys/class/input", "input") {
        if let Some(name) = read_text(d.join("name")) {
            if name.contains("093A:3012") {
                let inh = d.join("inhibited");
                if inh.exists() {
                    devs.push(inh);
                }
            }
        }
    }
    if devs.is_empty() {
        return;
    }
    let currently_inhibited = devs
        .iter()
        .any(|p| read_text(p).as_deref() == Some("1"));
    let target = if currently_inhibited { "0\n" } else { "1\n" };
    for p in &devs {
        let _ = fs::write(p, target);
    }
    let disabled = !currently_inhibited;
    println!("a16-hotkeys: touchpad {}", if disabled { "disabled" } else { "enabled" });
    notify_desktop(
        if disabled { "Touchpad: Disabled" } else { "Touchpad: Enabled" },
        "Toggled via hotkey",
    );
}

fn profile_label(mode: &str) -> &'static str {
    match mode {
        "low-power" => "Low Power",
        "quiet" => "Quiet",
        "balanced" => "Balanced",
        "performance" => "Performance",
        "max-power" => "Max Power",
        _ => "Balanced",
    }
}

fn handle_camera_toggle() {
    let mut targets: Vec<(String, String, bool)> = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/bus/i2c/devices") {
        for e in entries.flatten() {
            let path = e.path();
            let Some(dev_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(modalias_name) = read_text(path.join("name")) else {
                continue;
            };
            if modalias_name == "ov02c10" || modalias_name == "hm1092" {
                let bound = path.join("driver").exists();
                targets.push((dev_name.to_string(), modalias_name, bound));
            }
        }
    }
    if targets.is_empty() {
        notify_desktop("Camera", "No camera sensors found");
        return;
    }
    let any_bound = targets.iter().any(|(_, _, b)| *b);
    let action = if any_bound { "unbind" } else { "bind" };
    for (dev, drv, bound) in &targets {
        if (any_bound && *bound) || (!any_bound && !*bound) {
            let sysfs = format!("/sys/bus/i2c/drivers/{}/{}", drv, action);
            let _ = fs::write(&sysfs, format!("{}\n", dev));
        }
    }
    let _ = fs::write(
        "/sys/class/leds/orange:indicator/brightness",
        if any_bound { "1\n" } else { "0\n" },
    );
    println!(
        "a16-hotkeys: camera {} ({} sensors)",
        if any_bound { "disabled" } else { "enabled" },
        targets.len()
    );
    notify_desktop(
        if any_bound {
            "Camera: Disabled (Privacy)"
        } else {
            "Camera: Enabled"
        },
        "Toggled via hotkey",
    );
}

fn handle_display_off(saved_brightness: &mut Option<u32>) {
    let cur = read_text(BACKLIGHT_PATH)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    if cur > 0 {
        *saved_brightness = Some(cur);
        let _ = fs::write(BACKLIGHT_PATH, "0\n");
        println!("a16-hotkeys: display backlight off (saved {})", cur);
    } else {
        let restore = saved_brightness.unwrap_or(614).max(50);
        let _ = fs::write(BACKLIGHT_PATH, format!("{}\n", restore));
        println!("a16-hotkeys: display backlight restored ({})", restore);
    }
}

pub fn daemon_hotkeys() -> i32 {
    let mut ev_path = None;
    for _ in 0..30 {
        if let Some(p) = find_kbd_event() {
            if p.exists() {
                ev_path = Some(p);
                break;
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    let Some(ev_path) = ev_path else {
        eprintln!("a16-hotkeys: 0B05:4B42 keyboard input device not found");
        return 1;
    };
    println!(
        "a16-hotkeys: listening on {} (Fn-row: touchpad, kbd-bl, display-off, micmute, profile)",
        ev_path.display()
    );
    let _ = sync_micmute_led();

    let Ok(mut f) = File::open(&ev_path) else {
        eprintln!("a16-hotkeys: failed to open {}", ev_path.display());
        return 1;
    };

    let mut saved_brightness: Option<u32> = None;
    // struct input_event on 64-bit Linux: { i64 tv_sec, i64 tv_usec, u16 type, u16 code, i32 value } = 24 bytes
    let mut buf = [0u8; 24];
    while f.read_exact(&mut buf).is_ok() {
        let ev_type = u16::from_ne_bytes([buf[16], buf[17]]);
        let code = u16::from_ne_bytes([buf[18], buf[19]]);
        let value = i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]);
        if ev_type != EV_KEY || value != 1 {
            continue;
        }
        if PROFILE_KEYS.contains(&code) {
            let cur = current_mode();
            let idx = CYCLE.iter().position(|&m| m == cur).unwrap_or(2);
            let nxt = CYCLE[(idx + 1) % CYCLE.len()];
            if let Ok(label) = set_profile(nxt, true) {
                println!("a16-hotkeys: switched profile {} -> {}", cur, nxt);
                notify_desktop(&format!("Power Profile: {}", label), "Switched via hotkey");
            }
        } else {
            match code {
                KEY_F21 => handle_touchpad_toggle(),
                KEY_KBDILLUMTOGGLE => handle_kbd_backlight(0, true),
                KEY_KBDILLUMUP => handle_kbd_backlight(1, false),
                KEY_KBDILLUMDOWN => handle_kbd_backlight(-1, false),
                KEY_DISPLAY_OFF => handle_display_off(&mut saved_brightness),
                KEY_MICMUTE => handle_micmute(),
                KEY_CAMERA => handle_camera_toggle(),
                KEY_PROG1 => {
                    let cur = current_mode();
                    let label = profile_label(&cur);
                    let cap = read_text("/sys/class/power_supply/qcom-battmgr-bat/capacity")
                        .unwrap_or_else(|| "?".to_string());
                    let limit = read_text(
                        "/sys/class/power_supply/qcom-battmgr-bat/charge_control_end_threshold",
                    )
                    .unwrap_or_else(|| "?".to_string());
                    notify_desktop(
                        &format!("Zenbook A16 — {}", label),
                        &format!("Battery {}% (charge limit {}%)", cap, limit),
                    );
                }
                _ => {}
            }
        }
    }
    0
}

// ==================== OLED LTM Daemon ====================

const LTM_ROWS: usize = 32;
const LTM_COLS: usize = 33;
const LUX_ON_THRESHOLD: f64 = 400.0;
const LUX_OFF_THRESHOLD: f64 = 250.0;
const LUX_TABLE_IN: [f64; 5] = [0.0, 100.0, 1000.0, 10000.0, 30000.0];
const LUX_TABLE_OUT: [f64; 5] = [0.0, 32.0 / 256.0, 128.0 / 256.0, 1.0, 1.0];

fn find_ltm_path() -> PathBuf {
    if let Ok(rd) = fs::read_dir("/sys/kernel/debug/dri") {
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for d in dirs {
            if let Ok(crd) = fs::read_dir(&d) {
                let mut crtcs: Vec<PathBuf> = crd.flatten().map(|e| e.path()).collect();
                crtcs.sort();
                for c in crtcs {
                    if c.file_name().map(|n| n.to_string_lossy().starts_with("crtc-")).unwrap_or(false) {
                        let p = c.join("ltm_vlut");
                        if read_text(&p).map(|s| s.contains("has_ltm=1")).unwrap_or(false) {
                            return p;
                        }
                    }
                }
            }
        }
    }
    PathBuf::from("/sys/kernel/debug/dri/ae01000.display-controller/crtc-0/ltm_vlut")
}

fn lux_to_strength(lux: f64) -> f64 {
    if lux <= LUX_TABLE_IN[0] {
        return LUX_TABLE_OUT[0];
    }
    for i in 0..(LUX_TABLE_IN.len() - 1) {
        let (x0, x1) = (LUX_TABLE_IN[i], LUX_TABLE_IN[i + 1]);
        if lux <= x1 {
            let t = (lux - x0) / (x1 - x0);
            return LUX_TABLE_OUT[i] + t * (LUX_TABLE_OUT[i + 1] - LUX_TABLE_OUT[i]);
        }
    }
    LUX_TABLE_OUT[LUX_TABLE_OUT.len() - 1]
}

fn build_sunlit_vlut(strength: f64) -> Vec<u8> {
    let max_val = ((1u32 << 10) - 1) as f64;
    let s = strength.clamp(0.0, 1.0);
    let mut out = Vec::with_capacity(LTM_ROWS * LTM_COLS * 4);
    for row in 0..LTM_ROWS {
        let local_luma = row as f64 / (LTM_ROWS - 1) as f64;
        let local_boost = s * (0.28 * (1.0 - 0.55 * local_luma));
        for col in 0..LTM_COLS {
            let x = col as f64 / (LTM_COLS - 1) as f64;
            let lift = local_boost * (PI * x).sin() * (1.0 - 0.4 * x);
            let scurve = -0.06 * s * (2.0 * PI * x).sin();
            let y = (x + lift + scurve).clamp(0.0, 1.0);
            let v = (y * max_val).round() as u32;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn get_lux() -> Option<f64> {
    let (rc, out, _) = run_capture(
        "busctl",
        &["get-property", "org.steinerd", "/org/steinerd", "org.steinerd.Sensors1", "Light"],
    );
    if rc != 0 {
        return None;
    }
    let mut parts = out.split_whitespace();
    if parts.next() == Some("d") {
        parts.next()?.parse::<f64>().ok()
    } else {
        None
    }
}

fn apply_lux(lux: f64, ltm_path: &PathBuf, active: &mut bool, last_strength: &mut f64) {
    if lux < 0.0 {
        return;
    }
    if !*active && lux >= LUX_ON_THRESHOLD {
        *active = true;
    } else if *active && lux < LUX_OFF_THRESHOLD {
        *active = false;
        let _ = fs::write(ltm_path, b"off\n");
        *last_strength = -1.0;
        println!("a16-ltm: lux={:.1} -> OFF", lux);
    }
    if *active {
        let s = lux_to_strength(lux);
        if (s - *last_strength).abs() >= 0.03 {
            match fs::write(ltm_path, build_sunlit_vlut(s)) {
                Ok(_) => {
                    *last_strength = s;
                    println!("a16-ltm: lux={:.1} -> strength={:.2}", lux, s);
                }
                Err(e) => eprintln!("a16-ltm: write failed: {}", e),
            }
        }
    }
}

pub fn daemon_ltm() -> i32 {
    install_sig_handlers();
    let ltm_path = find_ltm_path();
    let mut active = false;
    let mut last_strength = -1.0_f64;

    println!(
        "a16-ltm: watching org.steinerd Light (event-driven D-Bus) -> {}",
        ltm_path.display()
    );

    if let Some(lux) = get_lux() {
        apply_lux(lux, &ltm_path, &mut active, &mut last_strength);
    }

    while !STOP.load(Ordering::SeqCst) {
        let mut child = match Command::new("busctl")
            .args([
                "monitor",
                "--json=short",
                "--match",
                "type='signal',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',path='/org/steinerd'",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("a16-ltm: failed to spawn busctl monitor: {}", e);
                thread::sleep(Duration::from_secs(2));
                continue;
            }
        };

        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                if STOP.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(line) = line else { break };
                if !line.contains("\"Light\"") {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if let Some(lux) = v
                        .pointer("/payload/data/1/Light/data")
                        .and_then(|x| x.as_f64())
                    {
                        apply_lux(lux, &ltm_path, &mut active, &mut last_strength);
                    }
                }
            }
        }

        let _ = child.kill();
        let _ = child.wait();
        if !STOP.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(2));
        }
    }

    let _ = fs::write(&ltm_path, b"off\n");
    println!("a16-ltm: stopped (LTM off)");
    0
}
