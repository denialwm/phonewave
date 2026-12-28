use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

pub const BAT_DIR: &str = "/sys/class/power_supply/qcom-battmgr-bat";
pub const PROF_STATE: &str = "/run/a16-profile-mode";
pub const AC_STATE: &str = "/run/a16-ac-online";
pub const PERSIST_DIR: &str = "/var/lib/a16";
pub const GPU_DEVFREQ: &str = "/sys/class/devfreq/3d00000.gpu";

pub fn read_text(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_text_or(path: impl AsRef<Path>, default: &str) -> String {
    read_text(path).unwrap_or_else(|| default.to_string())
}

pub fn read_i64(path: impl AsRef<Path>) -> Option<i64> {
    read_text(path)?.parse::<i64>().ok()
}

pub fn write_text(path: impl AsRef<Path>, val: &str) -> std::io::Result<()> {
    fs::write(path, val)
}

pub fn glob_dir(dir: &str, prefix: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let name = ent.file_name();
            if name.to_string_lossy().starts_with(prefix) {
                out.push(ent.path());
            }
        }
    }
    out.sort();
    out
}

pub fn find_platform_profile_dir() -> PathBuf {
    for d in glob_dir("/sys/class/platform-profile", "platform-profile-") {
        if d.join("profile").exists() {
            return d;
        }
    }
    PathBuf::from("/sys/class/platform-profile/platform-profile-0")
}

pub fn find_fan_input() -> Option<PathBuf> {
    for d in glob_dir("/sys/class/hwmon", "hwmon") {
        let f = d.join("fan1_input");
        if f.exists() {
            return Some(f);
        }
    }
    None
}

pub fn find_fn_lock() -> Option<PathBuf> {
    if let Ok(rd) = fs::read_dir("/sys/bus/hid/devices") {
        let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.file_name()
                .map(|n| n.to_string_lossy().contains(":0B05:"))
                .unwrap_or(false)
            {
                let f = p.join("fn_lock");
                if f.exists() {
                    return Some(f);
                }
            }
        }
    }
    None
}

pub fn find_vadc_dir() -> PathBuf {
    for d in glob_dir("/sys/bus/iio/devices", "iio:device") {
        if let Some(name) = read_text(d.join("name")) {
            if name.contains("vadc") || name.contains("pmk8850") {
                return d;
            }
        }
    }
    PathBuf::from("/sys/bus/iio/devices/iio:device0")
}

pub fn is_ac_online() -> bool {
    let mut dirs = glob_dir("/sys/class/power_supply", "ucsi-source-psy-");
    dirs.push(PathBuf::from("/sys/class/power_supply/qcom-battmgr-ac"));
    dirs.push(PathBuf::from("/sys/class/power_supply/qcom-battmgr-wls"));
    for d in dirs {
        if read_text(d.join("online")).as_deref() == Some("1") {
            return true;
        }
    }
    false
}

pub fn run_capture(prog: &str, args: &[&str]) -> (i32, String, String) {
    match Command::new(prog).args(args).output() {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            String::from_utf8_lossy(&o.stdout).trim().to_string(),
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        ),
        Err(e) => (1, String::new(), e.to_string()),
    }
}

pub fn svc_state(unit: &str) -> String {
    let (_, out, _) = run_capture("systemctl", &["is-active", unit]);
    if out.is_empty() {
        "inactive".to_string()
    } else {
        out
    }
}

pub fn is_root() -> bool {
    unsafe { libc_geteuid() == 0 }
}

extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}

pub fn notify_desktop(title: &str, body: &str) {
    if !Path::new("/run/user/1000/bus").exists() {
        return;
    }
    let title = title.to_string();
    let body = body.to_string();
    thread::spawn(move || {
        let mut cmd = Command::new("busctl");
        cmd.args([
            "--user",
            "call",
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            "susssasa{sv}i",
            "a16-power",
            "9161",
            "",
            &title,
            &body,
            "0",
            "1",
            "transient",
            "b",
            "true",
            "2000",
        ])
        .env("XDG_RUNTIME_DIR", "/run/user/1000")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if is_root() {
            cmd.uid(1000).gid(1000);
        }
        let _ = cmd.status();
    });
}

pub fn set_profile(mode: &str, save: bool) -> Result<&'static str, String> {
    // (ec_mode, cpu_gov, c0_max_khz, c12_max_khz, gpu_min_hz, gpu_max_hz, ppd, label)
    let (ec_mode, cpu_gov, c0_max, c12_max, gpu_min, gpu_max, ppd, label) = match mode {
        "low-power" => (
            "quiet",
            "schedutil",
            Some("2208000"),
            Some("2400000"),
            "310000000",
            "760000000",
            "power-saver",
            "Low Power",
        ),
        "quiet" => (
            "quiet",
            "schedutil",
            None,
            None,
            "310000000",
            "1850000000",
            "power-saver",
            "Quiet",
        ),
        "balanced" => (
            "balanced",
            "schedutil",
            None,
            None,
            "310000000",
            "1850000000",
            "balanced",
            "Balanced",
        ),
        "performance" => (
            "performance",
            "schedutil",
            None,
            None,
            "310000000",
            "1850000000",
            "performance",
            "Performance",
        ),
        "max-power" => (
            "performance",
            "performance",
            None,
            None,
            "1850000000",
            "1850000000",
            "performance",
            "Max Power",
        ),
        _ => {
            return Err(format!(
                "Unknown profile '{}'. Use: low-power|quiet|balanced|performance|max-power",
                mode
            ))
        }
    };

    let prof_path = find_platform_profile_dir().join("profile");
    write_text(&prof_path, ec_mode).map_err(|e| format!("Failed writing {}: {}", prof_path.display(), e))?;

    for pol in glob_dir("/sys/devices/system/cpu/cpufreq", "policy") {
        let _ = write_text(pol.join("scaling_governor"), cpu_gov);
        let is_c0 = pol
            .file_name()
            .map(|n| n.to_string_lossy() == "policy0")
            .unwrap_or(false);
        let target_max = if is_c0 { c0_max } else { c12_max };
        if let Some(cap) = target_max {
            let _ = write_text(pol.join("scaling_max_freq"), cap);
        } else if let Some(hw_max) = read_text(pol.join("cpuinfo_max_freq")) {
            let _ = write_text(pol.join("scaling_max_freq"), &hw_max);
        }
    }
    // Order matters: raise max before raising min, lower min before lowering max
    let _ = write_text(format!("{}/min_freq", GPU_DEVFREQ), "310000000");
    let _ = write_text(format!("{}/max_freq", GPU_DEVFREQ), gpu_max);
    let _ = write_text(format!("{}/min_freq", GPU_DEVFREQ), gpu_min);
    let _ = write_text(PROF_STATE, mode);

    if save {
        let _ = fs::create_dir_all(PERSIST_DIR);
        let key = if is_ac_online() { "profile-ac" } else { "profile-dc" };
        let _ = write_text(format!("{}/{}", PERSIST_DIR, key), mode);
    }

    let ppd_s = ppd.to_string();
    thread::spawn(move || {
        let _ = Command::new("busctl")
            .args([
                "set-property",
                "org.freedesktop.UPower.PowerProfiles",
                "/org/freedesktop/UPower/PowerProfiles",
                "org.freedesktop.UPower.PowerProfiles",
                "ActiveProfile",
                "s",
                &ppd_s,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });

    let log_msg = format!(
        "Set profile -> {} (EC={}, cpu_gov={}, c0_max={}, c1_max={}, gpu={}..{})",
        mode,
        read_text_or(&prof_path, "?"),
        read_text_or("/sys/devices/system/cpu/cpufreq/policy6/scaling_governor", "?"),
        read_text_or("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq", "?"),
        read_text_or("/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq", "?"),
        read_text_or(format!("{}/min_freq", GPU_DEVFREQ), "?"),
        read_text_or(format!("{}/max_freq", GPU_DEVFREQ), "?")
    );
    let _ = Command::new("logger")
        .args(["-t", "a16-power-profile", &log_msg])
        .status();

    Ok(label)
}

pub fn handle_udev_power() {
    let ac = if is_ac_online() { "1" } else { "0" };
    if read_text(AC_STATE).as_deref() == Some(ac) {
        return;
    }
    let _ = write_text(AC_STATE, ac);

    let (target, src) = if ac == "1" {
        (
            read_text_or(format!("{}/profile-ac", PERSIST_DIR), "performance"),
            "AC connected",
        )
    } else {
        (
            read_text_or(format!("{}/profile-dc", PERSIST_DIR), "balanced"),
            "On battery",
        )
    };

    if let Ok(label) = set_profile(&target, false) {
        notify_desktop(&format!("Power Profile: {}", label), src);
    }
}
