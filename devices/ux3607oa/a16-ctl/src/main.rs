mod daemons;
mod diag;
mod face;
mod firmware;
mod power;
mod sys;
mod uefi;

use std::env;
use std::fs;
use std::process::{Command, Stdio};

use sys::{
    find_fan_input, find_fn_lock, find_platform_profile_dir, handle_udev_power, read_text,
    read_text_or, run_capture, set_profile, svc_state, write_text, BAT_DIR, GPU_DEVFREQ,
    PERSIST_DIR, PROF_STATE,
};

fn usage() {
    print!(
        r#"a16-ctl — ASUS Zenbook A16 (UX3607OA / Qualcomm Glymur) control utility

Usage:
  a16-ctl [command] [args...]
  a16-ctl -h | --help | help
  a16-ctl <command> -h

Commands:
  status        Hardware, EC, BIOS, battery, fan, services, face & TPM2 summary (default)
  profile       Performance/thermal profile (low-power|quiet|balanced|performance|max-power)
  charge        Battery charge limit (60-100) or 24h "full" top-up
  fn            Keyboard Fn-lock (0=media keys, 1=F1-F12)
  power         Live 13-rail Qualcomm SPEL wattage telemetry (-w to watch)
  sensors       Live temperatures, fan RPM, voltages & clocks (-w to watch)
  doctor        Hardware, driver, security & service health checks
  export        Export privacy-scrubbed diagnostic bundle (.tar.gz)
  ltm           Sunlight-adaptive OLED DPU 12.2 LTM (on|off|status)
  hpd           AON Human Presence Detection auto-lock (on|off|status)
  sliders       ASUS touchpad edge sliders (on|off|status)
  face          Active-IR face unlock (test|enroll|verify|status|enable|disable)
  tpm           Qualcomm QSEECOM fTPM 2.0 (status|seal|unseal)
  bios          UEFI/BIOS status, Setup vars, backup, capsule flash & enter setup
  logo          Custom UEFI boot logo (status|set|verify|reset)
  firmware      Extract UX3607OA firmware (incl. USB4 v1/v2) from Windows (status|extract)

Run "a16-ctl <command> -h" for detailed usage.
"#
    );
}

fn cmd_help(cmd: &str) {
    match cmd {
        "status" => println!(
            "Usage: a16-ctl [status]\n\
             Shows live profile (active, EC, saved AC/DC), battery & charge limit, fan RPM,\n\
             Fn-Lock, BIOS/EC versions, LTM, HPD, hotkeys, edge sliders, IR face & TPM 2.0."
        ),
        "profile" => println!(
            "Usage: a16-ctl profile [low-power|quiet|balanced|performance|max-power]\n\
             Show or switch performance/thermal profile (remembered separately for AC and DC):\n\
               low-power    EC quiet + CPU cap (2.21/2.40 GHz) + GPU 760 MHz cap + schedutil\n\
               quiet        Low-noise EC profile + schedutil (full boost available)\n\
               balanced     Standard EC profile + schedutil\n\
               performance  High-TDP EC profile + schedutil\n\
               max-power    EC performance (53W / 3840 RPM) + CPU performance gov + GPU 1.85 GHz floor\n\
             Also cycled with the profile hotkey right of F12."
        ),
        "charge" => println!(
            "Usage: a16-ctl charge [60-100|full]\n\
             Show or set battery charge limit (%) (off / uncapped until set).\n\
               full         Temporarily sets limit to 100% for 24h, then reverts automatically."
        ),
        "fn" | "fn-lock" => println!(
            "Usage: a16-ctl fn [0|1]\n\
             Show or set keyboard Fn-Lock (0 = media keys default, 1 = F1-F12 default)."
        ),
        "power" => println!(
            "Usage: a16-ctl power [-w] [-i SEC]\n\
             Show live per-rail Qualcomm SPEL power telemetry (SoC, CPU clusters, GPU, NPU, DRAM, Sys).\n\
               -w           Watch continuously (default 1s refresh)\n\
               -i SEC       Sample interval in seconds"
        ),
        "sensors" => println!(
            "Usage: a16-ctl sensors [-w] [-i SEC]\n\
             Show live CPU/GPU clocks, grouped temperatures (CPU/GPU/NPU/DDR/EC/PMIC/Wi-Fi/Battery),\n\
             fan RPM, battery V/W, PMK8850 VPH_PWR and USB-C PD input.\n\
               -w           Watch continuously (default 1s refresh)\n\
               -i SEC       Refresh interval in seconds (with -w)"
        ),
        "doctor" => println!(
            "Usage: a16-ctl doctor [--no-color]\n\
             Run read-only pass/warn/fail health checks across kernel, Secure Boot, fTPM 2.0,\n\
             NVMe/IOMMU, remoteprocs (ADSP/CDSP/SOCCP), SPSS, GPU/OLED, Wi-Fi/BT, audio,\n\
             cameras, EC/fan/Fn-Lock, PMK8850 VADC, core services and failed systemd units."
        ),
        "export" => println!(
            "Usage: a16-ctl export [output.tar.gz]\n\
             Export a privacy-scrubbed diagnostic archive (system, doctor, sensors, power,\n\
             services, dmesg warnings). Strips DMI serials/UUID, machine-id, MACs & IPs.\n\
             Default output: /tmp/a16-diag-YYYYMMDD-HHMMSS.tar.gz"
        ),
        "ltm" => println!(
            "Usage: a16-ctl ltm [on|off|status]\n\
             Control sunlight-adaptive OLED DPU 12.2 hardware LTM (a16-ltm.service)."
        ),
        "hpd" => println!(
            "Usage: a16-ctl hpd [on|off|status]\n\
             Control AON Human Presence Detection auto-lock (a16-hpd.service)."
        ),
        "sliders" => println!(
            "Usage: a16-ctl sliders [on|off|status]\n\
             Control ASUS Smart Gesture touchpad edge sliders (asus-edge-sliders.service)."
        ),
        "face" => println!(
            "Usage: a16-ctl face <fetch-models|test|enroll USER|verify USER|status|enable|disable>\n\
             Manage Active-IR neural face unlock (hm1092 + ir:flash + TPM 2.0 PCR 7):\n\
               fetch-models Download & SHA-256 verify YuNet + SFace ONNX models to /var/lib/a16-face/models\n\
               test         Capture an IR frame and check face detection & active-IR delta\n\
               enroll USER  Enroll USER (auto-fetches models if needed; sealed to TPM 2.0 PCR 7)\n\
               verify USER  Run a live verification test for USER\n\
               status       Show enrolled users and PAM hook state\n\
               enable       Enable IR face unlock for login / lock screen\n\
               disable      Disable IR face unlock in PAM"
        ),
        "tpm" => println!(
            "Usage: a16-ctl tpm <status|seal <in> <out.cred>|unseal <in.cred> <out>>\n\
             Qualcomm QSEECOM fTPM 2.0 utilities:\n\
               status                 Show TPM 2.0 support & PCR banks 0, 4, 7, 11\n\
               seal <in> <out.cred>   Seal a file to TPM 2.0 PCR 7\n\
               unseal <in.cred> <out> Unseal a TPM 2.0 credential"
        ),
        "bios" => println!(
            "Usage: a16-ctl bios <status|get|set|backup|flash|enter>\n\
             UEFI / BIOS utilities:\n\
               status                 Show DMI BIOS, EC fw, Secure Boot, ESRT & OEM vars (default)\n\
               get                    List all 17 mapped Setup toggles (incl. hidden options)\n\
               set <key> <val>        Modify a safe Setup toggle (auto-backs up Setup first)\n\
               backup [dir]           Back up Setup/OEM/BVVS EFI vars (default: /var/lib/a16/efi-backup)\n\
               flash <capsule>        Verify ESRT match & stage ASUS FMP BIOS capsule for next reboot\n\
               enter                  Reboot directly into UEFI Setup UI"
        ),
        "logo" | "boot-logo" => println!(
            "Usage: a16-ctl logo <status|set|verify|reset>\n\
             Custom UEFI boot logo (/boot/EFI/Logo/Logo.bmp + BVVS NVRAM):\n\
               status                 Show current Logo.bmp & BVVS state (default)\n\
               set <image> [opts]     Convert PNG/JPG/BMP/WEBP/GIF to 24-bit BI_RGB BMP (<= 640x480)\n\
                                      and enable BVVS (--max-width 640 --max-height 480)\n\
               verify [file]          Validate 24-bit BI_RGB BMP envelope (<= 640x480)\n\
               reset                  Remove Logo.bmp & BVVS; restore stock ASUS boot animation"
        ),
        "firmware" | "fw" => println!(
            "Usage: a16-ctl firmware <status|extract [SOURCE]> [--dest DIR]\n\
             Cleanroom firmware extractor for Windows DriverStore or ASUS BSP packages:\n\
               status                 Check installed firmware in /lib/firmware/qcom/glymur/ASUSTeK/UX3607OA\n\
               extract [SOURCE]       Auto-detect Windows NTFS partition (read-only) or scan SOURCE,\n\
                                      extracting ADSP/CDSP/SOCCP/GPU/Video/ICC and USB4 Port 0/1\n\
                                      router MCU images (usb4-router-legacy.bin, usb4-router-v2.bin)\n\
               --dest DIR             Override output directory (useful from a live USB before install)"
        ),
        _ => usage(),
    }
}

fn is_help(s: Option<&String>) -> bool {
    matches!(s.map(|x| x.as_str()), Some("-h" | "--help" | "help"))
}

fn cmd_status() -> i32 {
    let prof_dir = find_platform_profile_dir();
    let ec_prof = read_text_or(prof_dir.join("profile"), "n/a");
    let active_prof = read_text(PROF_STATE).unwrap_or_else(|| ec_prof.clone());
    let ac_saved = read_text_or(format!("{}/profile-ac", PERSIST_DIR), "performance");
    let dc_saved = read_text_or(format!("{}/profile-dc", PERSIST_DIR), "balanced");
    let cap = read_text_or(format!("{}/capacity", BAT_DIR), "?");
    let bst = read_text_or(format!("{}/status", BAT_DIR), "?");
    let lim = read_text_or(format!("{}/charge_control_end_threshold", BAT_DIR), "?");
    let fan = find_fan_input().and_then(read_text).unwrap_or_else(|| "0".to_string());
    let fnl = find_fn_lock().and_then(read_text).unwrap_or_else(|| "n/a".to_string());
    let bios_v = read_text_or("/sys/class/dmi/id/bios_version", "n/a");
    let ec_fw = read_text_or(prof_dir.join("device/fw_version"), "n/a");

    let mut enrolled = Vec::new();
    if let Ok(rd) = fs::read_dir("/var/lib/a16-face") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(u) = n.strip_suffix(".cred") {
                enrolled.push(u.to_string());
            }
        }
    }
    enrolled.sort();
    let face_s = if enrolled.is_empty() {
        "not enrolled (run: sudo a16-ctl face enroll alarm)".to_string()
    } else {
        format!("enrolled ({})", enrolled.join(", "))
    };
    let (_, tpm_out, _) = run_capture("systemd-analyze", &["has-tpm2"]);
    let tpm_s = tpm_out.lines().next().unwrap_or("n/a");

    println!("=== ASUS Zenbook A16 (UX3607OA) ===");
    println!("Profile      : {} (EC={}, saved AC={}, DC={})", active_prof, ec_prof, ac_saved, dc_saved);
    println!("Battery      : {}% ({}), charge limit: {}%", cap, bst, lim);
    println!("Fan          : {} RPM", fan);
    println!("Fn-Lock      : {}", fnl);
    println!("BIOS / EC    : {} / EC {}", bios_v, ec_fw);
    println!("OLED LTM svc : {}", svc_state("a16-ltm.service"));
    println!("AON HPD svc  : {}", svc_state("a16-hpd.service"));
    println!("Hotkeys svc  : {}", svc_state("a16-hotkeys.service"));
    println!("Edge sliders : {}", svc_state("asus-edge-sliders.service"));
    println!("IR Face      : {}", face_s);
    println!("TPM 2.0      : {}", tpm_s);
    0
}

fn cmd_profile(args: &[String]) -> i32 {
    if args.is_empty() {
        let prof_dir = find_platform_profile_dir();
        let cur = read_text(PROF_STATE).unwrap_or_else(|| read_text_or(prof_dir.join("profile"), "n/a"));
        println!("{}", cur);
        return 0;
    }
    match set_profile(&args[0], true) {
        Ok(_) => {
            let ec = read_text_or(find_platform_profile_dir().join("profile"), "?");
            let cpu = read_text_or("/sys/devices/system/cpu/cpufreq/policy6/scaling_governor", "?");
            let gpu = read_text_or(format!("{}/governor", GPU_DEVFREQ), "?");
            println!("Profile -> {} (EC={}, cpu={}, gpu={})", args[0], ec, cpu, gpu);
            0
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

fn cmd_charge(args: &[String]) -> i32 {
    let thr = format!("{}/charge_control_end_threshold", BAT_DIR);
    if args.is_empty() {
        println!("{}", read_text_or(&thr, "?"));
        return 0;
    }
    match args[0].as_str() {
        "full" | "full-once" => {
            let base = read_text_or(format!("{}/charge-limit", PERSIST_DIR), "80");
            if let Err(e) = write_text(&thr, "100") {
                eprintln!("Failed setting charge limit: {}", e);
                return 1;
            }
            let _ = Command::new("systemctl").args(["stop", "a16-charge-revert.timer"]).stderr(Stdio::null()).status();
            let revert = format!(
                "echo {} > {} && logger -t a16-ctl \"Instant Full Charge expired -> reverted charge limit to {}%\"",
                base, thr, base
            );
            let _ = Command::new("systemd-run")
                .args([
                    "--unit=a16-charge-revert",
                    "--on-active=24h",
                    "--timer-property=AccuracySec=1min",
                    "/bin/sh",
                    "-c",
                    &revert,
                ])
                .stdout(Stdio::null())
                .status();
            println!("Instant Full Charge -> 100% (will revert to {}% in 24h or on reboot)", base);
            0
        }
        val => {
            let _ = fs::create_dir_all(PERSIST_DIR);
            let _ = write_text(format!("{}/charge-limit", PERSIST_DIR), val);
            if let Err(e) = write_text(&thr, val) {
                eprintln!("Failed setting charge limit: {}", e);
                return 1;
            }
            let _ = Command::new("systemctl").args(["stop", "a16-charge-revert.timer"]).stderr(Stdio::null()).status();
            println!("Charge limit -> {}%", read_text_or(&thr, "?"));
            0
        }
    }
}

fn cmd_fn(args: &[String]) -> i32 {
    let Some(p) = find_fn_lock() else {
        eprintln!("hid-asus fn_lock sysfs not found");
        return 1;
    };
    if args.is_empty() {
        println!("{}", read_text_or(&p, "?"));
        return 0;
    }
    if let Err(e) = write_text(&p, &args[0]) {
        eprintln!("Failed writing fn_lock: {}", e);
        return 1;
    }
    println!("Fn-Lock -> {}", read_text_or(&p, "?"));
    0
}

fn cmd_service_toggle(unit: &str, name: &str, args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "on" | "enable" => {
            let st = Command::new("systemctl").args(["enable", "--now", unit]).status();
            if st.map(|s| s.success()).unwrap_or(false) {
                println!("{} enabled and started", name);
                0
            } else {
                1
            }
        }
        "off" | "disable" => {
            let st = Command::new("systemctl").args(["disable", "--now", unit]).status();
            if st.map(|s| s.success()).unwrap_or(false) {
                println!("{} stopped and disabled", name);
                0
            } else {
                1
            }
        }
        "status" => {
            let st = Command::new("systemctl").args(["status", "--no-pager", unit]).status();
            st.map(|s| s.code().unwrap_or(0)).unwrap_or(1)
        }
        _ => {
            eprintln!("Usage: a16-ctl {} [on|off|status]", name.to_lowercase());
            1
        }
    }
}

fn cmd_tpm(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            let _ = Command::new("systemd-analyze").arg("has-tpm2").status();
            Command::new("systemd-analyze").args(["pcrs", "0", "4", "7", "11"]).status().map(|s| s.code().unwrap_or(0)).unwrap_or(1)
        }
        "seal" if args.len() == 3 => {
            Command::new("systemd-creds")
                .args(["encrypt", "--with-key=tpm2", "--tpm2-pcrs=7", &args[1], &args[2]])
                .status()
                .map(|s| s.code().unwrap_or(0))
                .unwrap_or(1)
        }
        "unseal" if args.len() == 3 => {
            Command::new("systemd-creds")
                .args(["decrypt", &args[1], &args[2]])
                .status()
                .map(|s| s.code().unwrap_or(0))
                .unwrap_or(1)
        }
        _ => {
            cmd_help("tpm");
            1
        }
    }
}

fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    let cmd = argv.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if argv.len() > 1 { &argv[1..] } else { &[] };

    let code = match cmd {
        "-h" | "--help" | "help" => {
            if let Some(sub) = rest.first() {
                cmd_help(sub);
            } else {
                usage();
            }
            0
        }
        "status" => {
            if is_help(rest.first()) { cmd_help("status"); 0 } else { cmd_status() }
        }
        "profile" => {
            if is_help(rest.first()) { cmd_help("profile"); 0 } else { cmd_profile(rest) }
        }
        "charge" => {
            if is_help(rest.first()) { cmd_help("charge"); 0 } else { cmd_charge(rest) }
        }
        "fn" | "fn-lock" => {
            if is_help(rest.first()) { cmd_help("fn"); 0 } else { cmd_fn(rest) }
        }
        "power" => {
            if is_help(rest.first()) { cmd_help("power"); 0 } else { power::cmd_power(rest) }
        }
        "sensors" => {
            if is_help(rest.first()) { cmd_help("sensors"); 0 } else { diag::cmd_sensors(rest) }
        }
        "doctor" => {
            if is_help(rest.first()) { cmd_help("doctor"); 0 } else { diag::cmd_doctor(rest) }
        }
        "export" => {
            if is_help(rest.first()) { cmd_help("export"); 0 } else { diag::cmd_export(rest) }
        }
        "ltm" => {
            if is_help(rest.first()) { cmd_help("ltm"); 0 } else { cmd_service_toggle("a16-ltm.service", "OLED LTM", rest) }
        }
        "hpd" => {
            if is_help(rest.first()) { cmd_help("hpd"); 0 } else { cmd_service_toggle("a16-hpd.service", "AON HPD", rest) }
        }
        "sliders" => {
            if is_help(rest.first()) { cmd_help("sliders"); 0 } else { cmd_service_toggle("asus-edge-sliders.service", "Edge sliders", rest) }
        }
        "face" => {
            if is_help(rest.first()) { cmd_help("face"); 0 } else { face::cmd_face(rest) }
        }
        "tpm" => {
            if is_help(rest.first()) { cmd_help("tpm"); 0 } else { cmd_tpm(rest) }
        }
        "bios" => {
            if is_help(rest.first()) { cmd_help("bios"); 0 } else { uefi::cmd_bios(rest) }
        }
        "logo" | "boot-logo" => {
            if is_help(rest.first()) { cmd_help("logo"); 0 } else { uefi::cmd_logo(rest) }
        }
        "firmware" | "fw" => {
            if is_help(rest.first()) { cmd_help("firmware"); 0 } else { firmware::cmd_firmware(rest) }
        }
        "udev-power" => {
            handle_udev_power();
            0
        }
        "daemon" => match rest.first().map(|s| s.as_str()) {
            Some("hotkeys") => daemons::daemon_hotkeys(),
            Some("ltm") => daemons::daemon_ltm(),
            _ => {
                eprintln!("Usage: a16-ctl daemon <hotkeys|ltm>");
                1
            }
        },
        _ => {
            usage();
            1
        }
    };
    std::process::exit(code);
}
