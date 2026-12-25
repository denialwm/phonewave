use std::collections::BTreeMap;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use crate::sys::{find_fan_input, find_platform_profile_dir, glob_dir, read_i64, read_text, read_text_or};

fn read_energy() -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for d in glob_dir("/sys/class/powercap", "qcom-spel") {
        if let (Some(name), Some(ej)) = (read_text(d.join("name")), read_i64(d.join("energy_uj"))) {
            out.insert(name, ej);
        }
    }
    out
}

fn sample(interval: Duration) -> BTreeMap<String, f64> {
    let t0 = Instant::now();
    let e0 = read_energy();
    thread::sleep(interval);
    let dt = t0.elapsed().as_secs_f64().max(1e-3);
    let e1 = read_energy();
    let mut watts = BTreeMap::new();
    for (k, v0) in e0 {
        if let Some(v1) = e1.get(&k) {
            watts.insert(k, (v1 - v0) as f64 / dt / 1e6);
        }
    }
    watts
}

pub fn cmd_power(args: &[String]) -> i32 {
    let mut watch = false;
    let mut interval_sec = 1.0_f64;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-w" | "--watch" => watch = true,
            "-i" | "--interval" => {
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse::<f64>() {
                        interval_sec = v.max(0.1);
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let order = [
        ("soc", "SoC Total"),
        ("cl0", "CPU Cluster 0 (0-5)"),
        ("cl1", "CPU Cluster 1 (6-11)"),
        ("cl2", "CPU Cluster 2 (12-17)"),
        ("igpu", "Adreno X2-90 GPU"),
        ("nsp", "Hexagon v81 NPU"),
        ("dram", "LPDDR5X DRAM"),
        ("mmcx", "Multimedia (MMCX)"),
        ("infra", "SoC Infra"),
        ("sys", "System Total"),
    ];

    let dur = Duration::from_secs_f64(interval_sec);
    loop {
        let w = sample(dur);
        if watch {
            print!("\x1b[2J\x1b[H");
        }
        let prof = read_text_or(find_platform_profile_dir().join("profile"), "n/a");
        let fan = find_fan_input()
            .and_then(read_text)
            .unwrap_or_else(|| "0".to_string());
        println!("=== A16 Live Power (profile={}, fan={} RPM) ===", prof, fan);
        for (key, label) in &order {
            if let Some(val) = w.get(*key) {
                println!("  {:<24}: {:6.2} W", label, val);
            }
        }
        let _ = io::stdout().flush();
        if !watch {
            break;
        }
    }
    0
}
