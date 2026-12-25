use std::f64::consts::PI;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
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
const PROFILE_KEYS: [u16; 2] = [149, 203];
const CYCLE: [&str; 5] = ["low-power", "quiet", "balanced", "performance", "max-power"];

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
    println!("a16-hotkeys: listening on {} (key 149/203 -> 5-state profile)", ev_path.display());

    let Ok(mut f) = File::open(&ev_path) else {
        eprintln!("a16-hotkeys: failed to open {}", ev_path.display());
        return 1;
    };

    // struct input_event on 64-bit Linux: { i64 tv_sec, i64 tv_usec, u16 type, u16 code, i32 value } = 24 bytes
    let mut buf = [0u8; 24];
    while f.read_exact(&mut buf).is_ok() {
        let ev_type = u16::from_ne_bytes([buf[16], buf[17]]);
        let code = u16::from_ne_bytes([buf[18], buf[19]]);
        let value = i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]);
        if ev_type == EV_KEY && value == 1 && PROFILE_KEYS.contains(&code) {
            let cur = current_mode();
            let idx = CYCLE.iter().position(|&m| m == cur).unwrap_or(1);
            let nxt = CYCLE[(idx + 1) % CYCLE.len()];
            if let Ok(label) = set_profile(nxt, true) {
                println!("a16-hotkeys: switched profile {} -> {}", cur, nxt);
                notify_desktop(&format!("Power Profile: {}", label), "Switched via hotkey");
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
