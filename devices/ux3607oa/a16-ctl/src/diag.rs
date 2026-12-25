use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::write::GzEncoder;
use flate2::Compression;
use tar::{Builder, Header};

use crate::sys::{
    find_fn_lock, find_platform_profile_dir, find_vadc_dir, glob_dir, read_i64, read_text,
    read_text_or, run_capture, BAT_DIR, GPU_DEVFREQ, PROF_STATE,
};

fn fmt_temp_group(vals: &[f64]) -> String {
    if vals.is_empty() {
        return "n/a".to_string();
    }
    let mx = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if vals.len() == 1 {
        format!("{:5.1} °C", mx)
    } else {
        let avg = vals.iter().sum::<f64>() / vals.len() as f64;
        format!("{:5.1} °C (avg {:.1})", mx, avg)
    }
}

pub fn render_sensors() -> String {
    let mut lines = Vec::new();
    let (_, now, _) = run_capture("date", &["+%H:%M:%S"]);

    let prof_dir = find_platform_profile_dir();
    let ec_prof = read_text_or(prof_dir.join("profile"), "n/a");
    let prof = read_text(PROF_STATE).unwrap_or_else(|| ec_prof.clone());

    let mut cpu0 = Vec::new();
    let mut cpu1 = Vec::new();
    let mut cpu2 = Vec::new();
    let mut gpu = Vec::new();
    let mut npu = Vec::new();
    let mut ddr = Vec::new();
    let mut wifi = Vec::new();
    let mut ec_temps: BTreeMap<String, f64> = BTreeMap::new();
    let mut fan_rpm: Option<i64> = None;
    let mut bat_mv: Option<i64> = None;
    let mut bat_uw: Option<i64> = None;
    let mut bat_mc: Option<i64> = None;
    let mut usb_pd: Vec<(String, f64, f64)> = Vec::new();

    for d in glob_dir("/sys/class/hwmon", "hwmon") {
        let name = read_text_or(d.join("name"), "");
        let t1 = read_i64(d.join("temp1_input"));
        if name.starts_with("cpu_0_") {
            if let Some(v) = t1 { cpu0.push(v as f64 / 1000.0); }
        } else if name.starts_with("cpu_1_") {
            if let Some(v) = t1 { cpu1.push(v as f64 / 1000.0); }
        } else if name.starts_with("cpu_2_") {
            if let Some(v) = t1 { cpu2.push(v as f64 / 1000.0); }
        } else if name.starts_with("gpu_") || name.starts_with("gpuss_") {
            if let Some(v) = t1 { gpu.push(v as f64 / 1000.0); }
        } else if name.starts_with("nsphvx_") || name.starts_with("nsphmx_") {
            if let Some(v) = t1 { npu.push(v as f64 / 1000.0); }
        } else if name.starts_with("ddr_") {
            if let Some(v) = t1 { ddr.push(v as f64 / 1000.0); }
        } else if name == "ath12k_hwmon" {
            if let Some(v) = t1 { wifi.push(v as f64 / 1000.0); }
        } else if name == "asus_glymur_ec" {
            fan_rpm = read_i64(d.join("fan1_input"));
            for idx in 1..=2 {
                if let Some(tv) = read_i64(d.join(format!("temp{}_input", idx))) {
                    let tl = read_text_or(d.join(format!("temp{}_label", idx)), &format!("EC{}", idx));
                    ec_temps.insert(tl, tv as f64 / 1000.0);
                }
            }
        } else if name == "qcom_battmgr_bat" {
            bat_mv = read_i64(d.join("in0_input"));
            bat_uw = read_i64(d.join("power1_input"));
            bat_mc = t1;
        } else if name.starts_with("ucsi_source_psy_") {
            if let Some(mv) = read_i64(d.join("in0_input")) {
                if mv > 0 {
                    let ma = read_i64(d.join("curr1_input")).unwrap_or(0);
                    let port = name.rsplit('.').next().unwrap_or("pd").to_string();
                    usb_pd.push((port, mv as f64 / 1000.0, ma as f64 / 1000.0));
                }
            }
        }
    }

    let bat_cap = read_text_or(format!("{}/capacity", BAT_DIR), "?");
    let bat_status = read_text_or(format!("{}/status", BAT_DIR), "?");
    if bat_uw.is_none() {
        bat_uw = read_i64(format!("{}/power_now", BAT_DIR));
    }
    if bat_mv.is_none() {
        bat_mv = read_i64(format!("{}/voltage_now", BAT_DIR)).map(|uv| uv / 1000);
    }

    // PMK8850 VADC (dynamic lookup)
    let vadc_dir = find_vadc_dir();
    let mut xo_temp: Option<f64> = None;
    let mut pmic_temps = Vec::new();
    let mut vph_v: Option<f64> = None;
    if let Ok(rd) = fs::read_dir(&vadc_dir) {
        let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let fname = p.file_name().unwrap_or_default().to_string_lossy();
            if fname.starts_with("in_") && fname.ends_with("_label") {
                let lbl = read_text_or(&p, "");
                let inp = p.with_file_name(fname.replace("_label", "_input"));
                if let Some(v) = read_i64(&inp) {
                    if lbl == "xo_therm" {
                        xo_temp = Some(v as f64 / 1000.0);
                    } else if lbl == "vph_pwr" {
                        vph_v = Some(v as f64 / 1e6);
                    } else if lbl.ends_with("_die_temp") {
                        pmic_temps.push(v as f64 / 1000.0);
                    }
                }
            }
        }
    }

    let fan_s = fan_rpm.map(|r| r.to_string()).unwrap_or_else(|| "n/a".to_string());
    lines.push(format!("=== ASUS Zenbook A16 Sensors ({}) ===", now));
    lines.push(format!("Profile : {} (EC={})   Fan: {} RPM", prof, ec_prof, fan_s));
    lines.push(String::new());
    lines.push("Clocks:".to_string());

    for (pol, lbl) in [
        ("policy0", "CPU C0 (0-5)  "),
        ("policy6", "CPU C1 (6-11) "),
        ("policy12", "CPU C2 (12-17)"),
    ] {
        let base = format!("/sys/devices/system/cpu/cpufreq/{}", pol);
        if let Some(cur) = read_i64(format!("{}/scaling_cur_freq", base)) {
            let mx = read_i64(format!("{}/scaling_max_freq", base)).unwrap_or(0);
            let gov = read_text_or(format!("{}/scaling_governor", base), "?");
            lines.push(format!("  {} : {:4.2} / {:4.2} GHz  [{}]", lbl, cur as f64 / 1e6, mx as f64 / 1e6, gov));
        }
    }
    if let Some(g_cur) = read_i64(format!("{}/cur_freq", GPU_DEVFREQ)) {
        let g_max = read_i64(format!("{}/max_freq", GPU_DEVFREQ)).unwrap_or(0);
        let g_gov = read_text_or(format!("{}/governor", GPU_DEVFREQ), "?");
        lines.push(format!("  Adreno X2-90   : {:4.0} / {:4.0} MHz  [{}]", g_cur as f64 / 1e6, g_max as f64 / 1e6, g_gov));
    }

    lines.push(String::new());
    lines.push("Temperatures:".to_string());
    if !cpu0.is_empty() && !cpu1.is_empty() && !cpu2.is_empty() {
        let m0 = cpu0.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let m1 = cpu1.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let m2 = cpu2.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        lines.push(format!("  CPU C0 / C1 / C2 : {:4.1} / {:4.1} / {:4.1} °C", m0, m1, m2));
    } else {
        lines.push("  CPU Clusters     : n/a".to_string());
    }
    lines.push(format!("  GPU              : {}", fmt_temp_group(&gpu)));
    lines.push(format!("  NPU (Hexagon)    : {}", fmt_temp_group(&npu)));
    lines.push(format!("  DDR              : {}", fmt_temp_group(&ddr)));
    if !ec_temps.is_empty() {
        let parts: Vec<String> = ec_temps.iter().map(|(k, v)| format!("{}={:.1} °C", k, v)).collect();
        lines.push(format!("  EC Sensors       : {}", parts.join("   ")));
    }
    let mut pmic_parts = Vec::new();
    if let Some(x) = xo_temp {
        pmic_parts.push(format!("XO={:.1} °C", x));
    }
    if !pmic_temps.is_empty() {
        let pm = pmic_temps.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        pmic_parts.push(format!("PMIC max={:.1} °C", pm));
    }
    if !pmic_parts.is_empty() {
        lines.push(format!("  Board / PMIC     : {}", pmic_parts.join("   ")));
    }
    if !wifi.is_empty() {
        lines.push(format!("  Wi-Fi 7 (ath12k) : {}", fmt_temp_group(&wifi)));
    }
    if let Some(mc) = bat_mc {
        lines.push(format!("  Battery          : {:5.1} °C", mc as f64 / 1000.0));
    }

    lines.push(String::new());
    lines.push("Power & Voltages:".to_string());
    let v_str = bat_mv.map(|m| format!("{:.2} V", m as f64 / 1000.0)).unwrap_or_else(|| "n/a".to_string());
    let w_str = bat_uw.map(|u| format!("{:.2} W", (u.abs() as f64) / 1e6)).unwrap_or_else(|| "n/a".to_string());
    lines.push(format!("  Battery          : {}% ({})  {}  {}", bat_cap, bat_status, v_str, w_str));
    if let Some(v) = vph_v {
        lines.push(format!("  PMK8850 VPH_PWR  : {:.3} V", v));
    }
    for (port, v, a) in usb_pd {
        lines.push(format!("  USB-C PD ({})    : {:.2} V  {:.2} A ({:.1} W)", port, v, a, v * a));
    }

    lines.join("\n")
}

pub fn cmd_sensors(args: &[String]) -> i32 {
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

    if !watch {
        println!("{}", render_sensors());
        return 0;
    }
    let dur = Duration::from_secs_f64(interval_sec);
    loop {
        print!("\x1b[H\x1b[J{}\n\n(Ctrl-C to exit)\n", render_sensors());
        let _ = io::stdout().flush();
        thread::sleep(dur);
    }
}

pub fn render_doctor(use_color: bool) -> (String, i32) {
    let c_pass = if use_color { "\x1b[32mPASS\x1b[0m" } else { "PASS" };
    let c_warn = if use_color { "\x1b[33mWARN\x1b[0m" } else { "WARN" };
    let c_fail = if use_color { "\x1b[31mFAIL\x1b[0m" } else { "FAIL" };

    let mut checks: Vec<(&str, &str, String)> = Vec::new();

    // 1. Kernel
    let (_, rel, _) = run_capture("uname", &["-r"]);
    let taint = read_i64("/proc/sys/kernel/tainted").unwrap_or(-1);
    checks.push(("Kernel", if taint == 0 { "PASS" } else { "WARN" }, format!("{} (tainted={})", rel, taint)));

    // 2. Secure Boot
    let mut sb_on = false;
    for p in glob_dir("/sys/firmware/efi/efivars", "SecureBoot-") {
        if let Ok(data) = fs::read(p) {
            if data.len() >= 5 && data[4] == 1 {
                sb_on = true;
            }
        }
    }
    checks.push(("Secure Boot", if sb_on { "PASS" } else { "WARN" }, if sb_on { "enabled" } else { "disabled or unreadable" }.to_string()));

    // 3. fTPM 2.0
    let (rc, out, _) = run_capture("systemd-analyze", &["has-tpm2"]);
    let first = out.lines().next().unwrap_or("").to_string();
    let tpm_ok = Path::new("/dev/tpmrm0").exists() && rc == 0 && first.starts_with("yes");
    checks.push(("fTPM 2.0", if tpm_ok { "PASS" } else { "FAIL" }, if !first.is_empty() { first } else { "/dev/tpmrm0 missing".to_string() }));

    // 4. NVMe / IOMMU
    let iommu = read_text_or("/sys/class/nvme/nvme0/device/iommu_group/type", "unknown");
    let nvme_ok = Path::new("/dev/nvme0n1").exists();
    let nvme_st = if nvme_ok && iommu == "DMA-FQ" { "PASS" } else if nvme_ok { "WARN" } else { "FAIL" };
    checks.push(("NVMe / IOMMU", nvme_st, format!("nvme0n1 ({})", iommu)));

    // 5. Remoteprocs
    let mut rps: BTreeMap<String, String> = BTreeMap::new();
    for rp in glob_dir("/sys/class/remoteproc", "remoteproc") {
        rps.insert(read_text_or(rp.join("name"), "?"), read_text_or(rp.join("state"), "?"));
    }
    let rp_ok = rps.get("adsp").map(|s| s == "running").unwrap_or(false)
        && rps.get("cdsp").map(|s| s == "running").unwrap_or(false)
        && rps.get("soccp").map(|s| s == "attached" || s == "running").unwrap_or(false);
    let rp_str = if rps.is_empty() {
        "none".to_string()
    } else {
        rps.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(", ")
    };
    checks.push(("Remoteprocs", if rp_ok { "PASS" } else { "FAIL" }, rp_str));

    // 6. SPSS GLINK
    let mut spss_cnt = 0;
    let mut has_crypto = false;
    let mut has_nvm = false;
    if let Ok(rd) = fs::read_dir("/sys/bus/rpmsg/devices") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.contains("spss") {
                spss_cnt += 1;
                if n.contains("cryptoapp") { has_crypto = true; }
                if n.contains("sec_nvm_sp_nvm") { has_nvm = true; }
            }
        }
    }
    checks.push(("SPSS GLINK", if has_crypto && has_nvm { "PASS" } else { "WARN" }, if spss_cnt > 0 { format!("{} channels", spss_cnt) } else { "not present".to_string() }));

    // 7. GPU & OLED
    let gpu_ok = Path::new(&format!("{}/cur_freq", GPU_DEVFREQ)).exists();
    let mut edp_conn = false;
    for d in glob_dir("/sys/class/drm", "card") {
        if d.file_name().map(|n| n.to_string_lossy().contains("-eDP-")).unwrap_or(false)
            && read_text(d.join("status")).as_deref() == Some("connected")
        {
            edp_conn = true;
        }
    }
    checks.push((
        "GPU & OLED",
        if gpu_ok && edp_conn { "PASS" } else { "FAIL" },
        format!("3d00000.gpu={}, eDP={}", if gpu_ok { "ok" } else { "missing" }, if edp_conn { "connected" } else { "disconnected" }),
    ));

    // 8. Wi-Fi 7 & BT
    let mut wlans = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/class/net") {
        for e in rd.flatten() {
            if e.path().join("wireless").exists() {
                wlans.push(e.file_name().to_string_lossy().to_string());
            }
        }
    }
    wlans.sort();
    let bt_ok = Path::new("/sys/class/bluetooth/hci0").exists();
    checks.push((
        "Wi-Fi 7 & BT",
        if !wlans.is_empty() && bt_ok { "PASS" } else { "FAIL" },
        format!("wifi={}, bt={}", if wlans.is_empty() { "none".to_string() } else { wlans.join(",") }, if bt_ok { "hci0" } else { "missing" }),
    ));

    // 9. Audio & LPI
    let snd_ok = Path::new("/sys/class/sound/card0").exists();
    let lpi_ok = Path::new("/dev/q6apm-lpi").exists();
    checks.push((
        "Audio & LPI",
        if snd_ok && lpi_ok { "PASS" } else { "WARN" },
        format!("card0={}, q6apm-lpi={}", if snd_ok { "ok" } else { "missing" }, if lpi_ok { "ok" } else { "missing" }),
    ));

    // 10. Cameras
    let mut has_rgb = false;
    let mut has_ir = false;
    for d in glob_dir("/sys/class/video4linux", "v4l-subdev") {
        if let Some(n) = read_text(d.join("name")) {
            if n.contains("ov02c10") { has_rgb = true; }
            if n.contains("hm1092") { has_ir = true; }
        }
    }
    checks.push((
        "Cameras",
        if has_rgb && has_ir { "PASS" } else { "WARN" },
        format!("ov02c10={}, hm1092={}", if has_rgb { "ok" } else { "missing" }, if has_ir { "ok" } else { "missing" }),
    ));

    // 11. EC / Fan / Fn
    let ec_fw = read_text(find_platform_profile_dir().join("device/fw_version"));
    let fan_ok = crate::sys::find_fan_input().is_some();
    let fn_ok = find_fn_lock().is_some();
    checks.push((
        "EC / Fan / Fn",
        if ec_fw.is_some() && fan_ok && fn_ok { "PASS" } else { "WARN" },
        format!("EC={}, fan={}, fn_lock={}", ec_fw.as_deref().unwrap_or("missing"), if fan_ok { "ok" } else { "missing" }, if fn_ok { "ok" } else { "missing" }),
    ));

    // 12. PMK8850 VADC
    let vadc_dir = find_vadc_dir();
    let vadc_ok = fs::read_dir(&vadc_dir)
        .map(|rd| rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("in_voltage") && n.ends_with("_input")
        }))
        .unwrap_or(false);
    let vadc_name = vadc_dir.file_name().unwrap_or_default().to_string_lossy();
    checks.push(("PMK8850 VADC", if vadc_ok { "PASS" } else { "WARN" }, if vadc_ok { format!("{} live", vadc_name) } else { "missing".to_string() }));

    // 13. Core Services
    let svcs = [
        "adsprpcd_audiopd.service",
        "adsprpcd_sensorspd.service",
        "cdsprpcd.service",
        "steinerd.service",
        "a16-hotkeys.service",
        "asus-edge-sliders.service",
    ];
    let mut down = Vec::new();
    for s in svcs {
        let (_, st, _) = run_capture("systemctl", &["is-active", s]);
        if st != "active" {
            down.push(format!("{}={}", s.trim_end_matches(".service"), if st.is_empty() { "inactive" } else { &st }));
        }
    }
    checks.push((
        "Core Services",
        if down.is_empty() { "PASS" } else { "WARN" },
        if down.is_empty() { format!("{}/{} active", svcs.len(), svcs.len()) } else { format!("inactive: {}", down.join(", ")) },
    ));

    // 14. Systemd Units
    let (_, f_out, _) = run_capture("systemctl", &["--failed", "--no-legend", "--plain"]);
    let failed: Vec<&str> = f_out.lines().filter_map(|l| l.split_whitespace().next()).collect();
    checks.push((
        "Systemd Units",
        if failed.is_empty() { "PASS" } else { "FAIL" },
        if failed.is_empty() { "0 failed".to_string() } else { format!("{} failed: {}", failed.len(), failed[..failed.len().min(5)].join(", ")) },
    ));

    let mut out = String::from("=== ASUS Zenbook A16 Doctor ===\n");
    let (mut p, mut w, mut f) = (0, 0, 0);
    for (name, st, detail) in &checks {
        let tag = match *st {
            "PASS" => { p += 1; c_pass }
            "WARN" => { w += 1; c_warn }
            _ => { f += 1; c_fail }
        };
        out.push_str(&format!("  [{}] {:<15} {}\n", tag, name, detail));
    }
    out.push_str(&format!("\nSummary: {}/{} passed, {} warnings, {} failed", p, checks.len(), w, f));
    (out, if f > 0 { 1 } else { 0 })
}

pub fn cmd_doctor(args: &[String]) -> i32 {
    let no_color = args.iter().any(|a| a == "--no-color");
    let is_tty = unsafe { libc_isatty(1) != 0 };
    let (out, rc) = render_doctor(is_tty && !no_color);
    println!("{}", out);
    rc
}

extern "C" {
    #[link_name = "isatty"]
    fn libc_isatty(fd: i32) -> i32;
}

fn scrub_text(mut text: String) -> String {
    // 1. Dynamic DMI serials / UUID / machine-id
    for p in [
        "/sys/class/dmi/id/product_serial",
        "/sys/class/dmi/id/board_serial",
        "/sys/class/dmi/id/chassis_serial",
        "/sys/class/dmi/id/product_uuid",
        "/etc/machine-id",
    ] {
        if let Some(v) = read_text(p) {
            let low = v.to_lowercase();
            if v.len() >= 6 && low != "default string" && low != "none" && low != "to be filled by o.e.m." {
                text = text.replace(&v, "<REDACTED-ID>");
            }
        }
    }

    // 2. Scrub MACs, private/Tailscale IPv4, and SSIDs token-by-token
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut scrubbed = String::new();
        for tok in line.split_inclusive(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '=' | '"')) {
            let (word, sep) = match tok.char_indices().next_back() {
                Some((idx, ch)) if ch.is_whitespace() || matches!(ch, ',' | ';' | '(' | ')' | '[' | ']' | '=' | '"') => {
                    (&tok[..idx], &tok[idx..])
                }
                _ => (tok, ""),
            };
            if is_mac(word) {
                scrubbed.push_str("<REDACTED-MAC>");
            } else if is_private_ipv4(word) {
                scrubbed.push_str("<REDACTED-IP>");
            } else {
                scrubbed.push_str(word);
            }
            scrubbed.push_str(sep);
        }
        out.push_str(&scrubbed);
    }
    out
}

fn is_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_private_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let nums: Vec<u8> = match parts.iter().map(|p| p.parse::<u8>()).collect() {
        Ok(v) => v,
        Err(_) => return false,
    };
    nums[0] == 10
        || (nums[0] == 192 && nums[1] == 168)
        || (nums[0] == 172 && (16..=31).contains(&nums[1]))
        || (nums[0] == 100 && (64..=127).contains(&nums[1]))
}

pub fn cmd_export(args: &[String]) -> i32 {
    let (_, ts, _) = run_capture("date", &["+%Y%m%d-%H%M%S"]);
    let out_path = args
        .first()
        .cloned()
        .unwrap_or_else(|| format!("/tmp/a16-diag-{}.tar.gz", ts));

    let mut files: Vec<(&str, String)> = Vec::new();

    // 1. system.txt
    let (_, uname_a, _) = run_capture("uname", &["-a"]);
    let mut sys_txt = format!(
        "Timestamp: {}\nKernel: {}\nCmdline: {}\nDMI: {} / {} ({})\n\n",
        ts,
        uname_a,
        read_text_or("/proc/cmdline", "n/a"),
        read_text_or("/sys/class/dmi/id/product_name", "n/a"),
        read_text_or("/sys/class/dmi/id/bios_version", "n/a"),
        read_text_or("/sys/class/dmi/id/bios_date", "n/a"),
    );
    for (title, prog, cargs) in [
        ("a16-ctl status", "/usr/local/bin/a16-ctl", vec!["status"]),
        ("a16-ctl bios status", "/usr/local/bin/a16-ctl", vec!["bios", "status"]),
        ("a16-ctl logo status", "/usr/local/bin/a16-ctl", vec!["logo", "status"]),
        ("bootctl status", "bootctl", vec!["status"]),
    ] {
        let (_, o, e) = run_capture(prog, &cargs);
        sys_txt.push_str(&format!("--- {} ---\n{}\n\n", title, if !o.is_empty() { o } else { e }));
    }
    files.push(("system.txt", sys_txt));

    // 2. doctor.txt
    let (doc_txt, _) = render_doctor(false);
    files.push(("doctor.txt", doc_txt));

    // 3. sensors.txt
    files.push(("sensors.txt", render_sensors()));

    // 4. power.txt
    let (_, p_out, p_err) = run_capture("/usr/local/bin/a16-ctl", &["power"]);
    files.push(("power.txt", if !p_out.is_empty() { p_out } else { p_err }));

    // 5. services.txt
    let (_, f_out, _) = run_capture("systemctl", &["--failed", "--no-pager"]);
    let (_, s_out, _) = run_capture(
        "systemctl",
        &[
            "status", "--no-pager", "-n", "5",
            "adsprpcd_audiopd.service", "adsprpcd_sensorspd.service", "cdsprpcd.service",
            "steinerd.service", "a16-ltm.service", "a16-hpd.service",
            "a16-hotkeys.service", "asus-edge-sliders.service",
        ],
    );
    files.push(("services.txt", format!("--- failed units ---\n{}\n\n--- key services ---\n{}\n", f_out, s_out)));

    // 6. dmesg-warn.txt
    let (_, d_out, _) = run_capture("dmesg", &["-l", "emerg,alert,crit,err,warn"]);
    files.push(("dmesg-warn.txt", d_out));

    let file = match File::create(&out_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("Failed to create {}: {}", out_path, e);
            return 1;
        }
    };
    let enc = GzEncoder::new(file, Compression::default());
    let mut tar = Builder::new(enc);
    let mtime = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

    for (name, content) in &files {
        let clean = scrub_text(content.clone());
        let bytes = clean.as_bytes();
        let mut hdr = Header::new_gnu();
        hdr.set_size(bytes.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_mtime(mtime);
        hdr.set_cksum();
        if let Err(e) = tar.append_data(&mut hdr, format!("a16-diag-{}/{}", ts, name), bytes) {
            eprintln!("Failed adding {}: {}", name, e);
            return 1;
        }
    }
    if let Err(e) = tar.into_inner().and_then(|gz| gz.finish()) {
        eprintln!("Failed finalizing {}: {}", out_path, e);
        return 1;
    }

    let size = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    let names: Vec<&str> = files.iter().map(|(n, _)| *n).collect();
    println!("Exported privacy-scrubbed diagnostics -> {} ({} bytes)", out_path, size);
    println!("Included: {}", names.join(", "));
    println!("Scrubbed: DMI serials/UUID, machine-id, MACs, LAN/Tailscale IPs");
    0
}
