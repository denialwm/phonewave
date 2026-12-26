use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use image::imageops::FilterType;
use sha2::{Digest, Sha256};

use crate::sys::{find_platform_profile_dir, glob_dir, is_root, read_text_or};

const ESRT_DIR: &str = "/sys/firmware/efi/esrt/entries";
const EFIVARS_DIR: &str = "/sys/firmware/efi/efivars";
const EFI_GLOBAL_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const SETUP_GUID: &str = "a04a27f4-df00-4d42-b552-39511302113d";
const BVVS_GUID: &str = "91b89306-5bac-4ae0-aab3-207ec12e989b";
const LOGO_PATH: &str = "/boot/EFI/Logo/Logo.bmp";
const CAPSULE_DIR: &str = "/boot/EFI/UpdateCapsule";
const BACKUP_DIR: &str = "/var/lib/a16/efi-backup";

// 6dcbd5ed-e82d-4c44-bda1-7194199ad92a in little-endian UEFI GUID bytes
const FMP_CAPSULE_GUID_LE: [u8; 16] = [
    0xed, 0xd5, 0xcb, 0x6d, 0x2d, 0xe8, 0x44, 0x4c,
    0xbd, 0xa1, 0x71, 0x94, 0x19, 0x9a, 0xd9, 0x2a,
];

struct SetupField {
    key: &'static str,
    off: usize,
    vals: &'static [(&'static str, u8)],
    writable: bool,
    desc: &'static str,
}

const SETUP_FIELDS: &[SetupField] = &[
    SetupField { key: "fast-boot",          off: 0x006d, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "Fast/Quick Boot" },
    SetupField { key: "quiet-boot",         off: 0x006e, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "Quiet Boot splash (hidden)" },
    SetupField { key: "uefi-os-fast-boot",  off: 0x0065, vals: &[("enabled", 0), ("disabled", 1)], writable: true,  desc: "UEFI OS Fast Boot (hidden)" },
    SetupField { key: "usb-boot",           off: 0x005c, vals: &[("enabled", 0), ("disabled", 1)], writable: true,  desc: "USB Boot support (hidden)" },
    SetupField { key: "network-boot",       off: 0x01cf, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "UEFI Network Boot" },
    SetupField { key: "network-stack",      off: 0x006f, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "Network Stack / PXE (hidden)" },
    SetupField { key: "http-boot",          off: 0x0071, vals: &[("disabled", 0), ("ipv4", 5), ("ipv6", 6), ("both", 7)], writable: true, desc: "HTTP/HTTPS Boot (hidden)" },
    SetupField { key: "touchpad",           off: 0x00f2, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "Internal Pointing Device" },
    SetupField { key: "fn-lock-opt",        off: 0x00e9, vals: &[("disabled", 0), ("enabled", 1)], writable: true,  desc: "Fn+Esc Fn-Lock hotkey" },
    SetupField { key: "myasus-autoinstall", off: 0x00ea, vals: &[("off", 0), ("on", 1)],           writable: true,  desc: "MyASUS Windows auto-install" },
    SetupField { key: "secure-boot-ctrl",   off: 0x01d0, vals: &[("disabled", 0), ("enabled", 1)], writable: false, desc: "Secure Boot Control (read-only here)" },
    SetupField { key: "io-wifi",            off: 0x01a2, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: Wi-Fi" },
    SetupField { key: "io-bluetooth",       off: 0x01a3, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: Bluetooth" },
    SetupField { key: "io-audio",           off: 0x01a5, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: HD Audio" },
    SetupField { key: "io-camera",          off: 0x00ef, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: CMOS Camera" },
    SetupField { key: "io-usb-ext",         off: 0x00f1, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: External USB Ports" },
    SetupField { key: "io-card-reader",     off: 0x019f, vals: &[("lock", 0), ("unlock", 1)],      writable: true,  desc: "I/O Security: Card Reader" },
];

fn read_efivar(name: &str, guid: &str) -> Option<(u32, Vec<u8>)> {
    let p = format!("{}/{}-{}", EFIVARS_DIR, name, guid);
    let raw = fs::read(p).ok()?;
    if raw.len() < 4 {
        return None;
    }
    let attrs = u32::from_le_bytes(raw[0..4].try_into().ok()?);
    Some((attrs, raw[4..].to_vec()))
}

fn write_efivar(name: &str, guid: &str, attrs: u32, payload: &[u8]) -> Result<(), String> {
    let p = format!("{}/{}-{}", EFIVARS_DIR, name, guid);
    if Path::new(&p).exists() {
        let _ = Command::new("chattr").args(["-i", &p]).stderr(Stdio::null()).status();
    }
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&attrs.to_le_bytes());
    buf.extend_from_slice(payload);
    fs::write(&p, buf).map_err(|e| format!("Failed writing {}: {}", p, e))
}

fn delete_efivar(name: &str, guid: &str) -> bool {
    let p = format!("{}/{}-{}", EFIVARS_DIR, name, guid);
    if Path::new(&p).exists() {
        let _ = Command::new("chattr").args(["-i", &p]).stderr(Stdio::null()).status();
        return fs::remove_file(&p).is_ok();
    }
    false
}

fn parse_guid_le(s: &str) -> Option<[u8; 16]> {
    let parts: Vec<&str> = s.trim().split('-').collect();
    if parts.len() != 5 {
        return None;
    }
    let d1 = u32::from_str_radix(parts[0], 16).ok()?;
    let d2 = u16::from_str_radix(parts[1], 16).ok()?;
    let d3 = u16::from_str_radix(parts[2], 16).ok()?;
    let d4 = u16::from_str_radix(parts[3], 16).ok()?;
    let d5 = u64::from_str_radix(parts[4], 16).ok()?;
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&d1.to_le_bytes());
    out[4..6].copy_from_slice(&d2.to_le_bytes());
    out[6..8].copy_from_slice(&d3.to_le_bytes());
    out[8..10].copy_from_slice(&d4.to_be_bytes());
    out[10..16].copy_from_slice(&d5.to_be_bytes()[2..8]);
    Some(out)
}

fn get_esrt() -> Vec<(String, String, u32, u32, u32)> {
    let mut out = Vec::new();
    for d in glob_dir(ESRT_DIR, "entry") {
        let name = d.file_name().unwrap_or_default().to_string_lossy().to_string();
        let fwc = read_text_or(d.join("fw_class"), "");
        let fwv = read_text_or(d.join("fw_version"), "0").parse::<u32>().unwrap_or(0);
        let fwt = read_text_or(d.join("fw_type"), "0").parse::<u32>().unwrap_or(0);
        let lstat = read_text_or(d.join("last_attempt_status"), "0").parse::<u32>().unwrap_or(0);
        out.push((name, fwc, fwv, fwt, lstat));
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

struct BmpInfo {
    width: i32,
    height: i32,
    file_bytes: usize,
    sha256: String,
    uniform_color: bool,
}

fn validate_zenbook_bmp(data: &[u8]) -> Result<BmpInfo, String> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return Err("Not a Windows BMP file".to_string());
    }
    let length = u32::from_le_bytes(data[2..6].try_into().unwrap()) as usize;
    let reserved = u32::from_le_bytes(data[6..10].try_into().unwrap());
    let start = u32::from_le_bytes(data[10..14].try_into().unwrap()) as usize;
    let dib = u32::from_le_bytes(data[14..18].try_into().unwrap());
    let w = i32::from_le_bytes(data[18..22].try_into().unwrap());
    let h = i32::from_le_bytes(data[22..26].try_into().unwrap());
    let planes = u16::from_le_bytes(data[26..28].try_into().unwrap());
    let bits = u16::from_le_bytes(data[28..30].try_into().unwrap());
    let compression = u32::from_le_bytes(data[30..34].try_into().unwrap());
    let raster = u32::from_le_bytes(data[34..38].try_into().unwrap()) as usize;

    if !(1..=640).contains(&w) || !(1..=480).contains(&h) {
        return Err(format!("Dimensions {}x{} outside 1..640 x 1..480 bottom-up envelope", w, h));
    }
    if (start, dib, planes, bits, compression) != (54, 40, 1, 24, 0) {
        return Err("Must be 24-bit uncompressed BI_RGB BITMAPINFOHEADER with no palette".to_string());
    }
    let wu = w as usize;
    let hu = h as usize;
    let stride = (3 * wu + 3) & !3;
    if length != data.len() || length != start + stride * hu {
        return Err(format!("BMP length mismatch (header={}, file={}, expected={})", length, data.len(), start + stride * hu));
    }
    if reserved != 0 || (raster != 0 && raster != stride * hu) {
        return Err("Unexpected BMP header metadata".to_string());
    }
    let first = &data[start..start + 3];
    let mut uniform = true;
    'outer: for y in 0..hu {
        let row = start + y * stride;
        for x in 0..wu {
            let p = row + x * 3;
            if &data[p..p + 3] != first {
                uniform = false;
                break 'outer;
            }
        }
    }
    Ok(BmpInfo {
        width: w,
        height: h,
        file_bytes: length,
        sha256: sha256_hex(data),
        uniform_color: uniform,
    })
}

pub fn cmd_bios(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "status" => bios_status(),
        "get" | "setup" => bios_get(),
        "set" | "setup-set" => bios_set(rest),
        "backup" | "setup-backup" => bios_backup(rest),
        "flash" | "stage-capsule" => bios_flash(rest),
        "enter" | "reboot-to-setup" => bios_enter(),
        _ => {
            eprintln!("Unknown bios subcommand '{}'. Run: a16-ctl bios -h", sub);
            1
        }
    }
}

fn bios_status() -> i32 {
    println!("=== UX3607OA UEFI / BIOS Status ===");
    println!(
        "DMI BIOS         : {} {} ({})",
        read_text_or("/sys/class/dmi/id/bios_vendor", "n/a"),
        read_text_or("/sys/class/dmi/id/bios_version", "n/a"),
        read_text_or("/sys/class/dmi/id/bios_date", "n/a")
    );
    println!(
        "EC Firmware      : {}",
        read_text_or(find_platform_profile_dir().join("device/fw_version"), "n/a")
    );
    let sb = read_efivar("SecureBoot", EFI_GLOBAL_GUID).map(|(_, d)| d);
    let sm = read_efivar("SetupMode", EFI_GLOBAL_GUID).map(|(_, d)| d);
    let sb_on = sb.as_ref().map(|d| d.first().copied() == Some(1)).unwrap_or(false);
    let sm_s = sm.as_ref().and_then(|d| d.first()).map(|b| b.to_string()).unwrap_or_else(|| "n/a".to_string());
    println!("Secure Boot      : {} (SetupMode={})", if sb_on { "enabled" } else { "disabled" }, sm_s);
    if let Some((_, osi)) = read_efivar("OsIndicationsSupported", EFI_GLOBAL_GUID) {
        if osi.len() >= 8 {
            let val = u64::from_le_bytes(osi[0..8].try_into().unwrap());
            println!("OsIndicationsSup : 0x{:04x} (Capsule-on-Disk={}, BootToFWUI={})", val, (val & 4) != 0, (val & 1) != 0);
        }
    }
    if let Some((_, ect)) = read_efivar("EC_THERMAL_CAP", "882f8c2b-9646-435f-8de5-f208ff80c1bd") {
        let hex: Vec<String> = ect.iter().map(|b| format!("{:02x}", b)).collect();
        println!("EC_THERMAL_CAP   : {}", hex.join(" "));
    }
    if let Some((_, mai)) = read_efivar("MyasusAutoInstall", "607005d5-3f75-4b2e-98f0-85ba66797a3e") {
        if let Some(b) = mai.first() {
            println!("MyasusAutoInstall: {}", b);
        }
    }
    println!("ESRT Entries:");
    for (name, fwc, fwv, fwt, lstat) in get_esrt() {
        let kind = match fwt {
            1 => "SystemFW",
            2 => "DeviceFW",
            3 => "Driver",
            _ => "Other",
        };
        println!("  {}: {:<8} class={} ver=0x{:x} ({}) last_status={}", name, kind, fwc, fwv, fwv, lstat);
    }
    let caps: Vec<String> = if Path::new(CAPSULE_DIR).is_dir() {
        glob_dir(CAPSULE_DIR, "").into_iter().map(|p| p.display().to_string()).collect()
    } else {
        Vec::new()
    };
    println!("Staged Capsules  : {}", if caps.is_empty() { "none".to_string() } else { caps.join(", ") });
    0
}

fn bios_get() -> i32 {
    let Some((attrs, cfg)) = read_efivar("Setup", SETUP_GUID) else {
        eprintln!("Failed to read UEFI Setup variable");
        return 1;
    };
    if cfg.len() != 1200 {
        eprintln!("Unexpected Setup variable size: {} (expected 1200)", cfg.len());
        return 1;
    }
    println!("=== UX3607OA UEFI Setup Variables (attrs=0x{:x}, 1200 bytes) ===", attrs);
    for f in SETUP_FIELDS {
        let cur = cfg[f.off];
        let lbl = f.vals.iter().find(|(_, v)| *v == cur).map(|(k, _)| (*k).to_string()).unwrap_or_else(|| format!("raw:{}", cur));
        let choices: Vec<&str> = f.vals.iter().map(|(k, _)| *k).collect();
        let tag = if f.writable { "" } else { " [RO]" };
        println!("  {:<20} = {:<10}  ({}){}  — {}", f.key, lbl, choices.join("|"), tag, f.desc);
    }
    0
}

fn bios_set(args: &[String]) -> i32 {
    if !is_root() {
        eprintln!("Must run as root to modify UEFI Setup variables.");
        return 1;
    }
    if args.len() != 2 {
        eprintln!("Usage: a16-ctl bios set <key> <value>");
        return 1;
    }
    let (key, val_s) = (args[0].as_str(), args[1].as_str());
    let Some(f) = SETUP_FIELDS.iter().find(|f| f.key == key) else {
        let valid: Vec<&str> = SETUP_FIELDS.iter().filter(|f| f.writable).map(|f| f.key).collect();
        eprintln!("Unknown key '{}'. Valid keys: {}", key, valid.join(", "));
        return 1;
    };
    if !f.writable {
        eprintln!("Refusing to modify read-only key '{}' from Linux (use UEFI Setup UI).", f.key);
        return 1;
    }
    let Some((_, new_val)) = f.vals.iter().find(|(k, _)| *k == val_s) else {
        let choices: Vec<&str> = f.vals.iter().map(|(k, _)| *k).collect();
        eprintln!("Invalid value '{}' for {}. Choices: {}", val_s, f.key, choices.join(", "));
        return 1;
    };
    let Some((attrs, mut buf)) = read_efivar("Setup", SETUP_GUID) else {
        eprintln!("Failed to read UEFI Setup variable.");
        return 1;
    };
    if buf.len() != 1200 {
        eprintln!("Unexpected Setup variable size.");
        return 1;
    }
    let _ = fs::create_dir_all(BACKUP_DIR);
    let bak = format!("{}/Setup.pre-edit.efivar", BACKUP_DIR);
    if !Path::new(&bak).exists() {
        let _ = fs::copy(format!("{}/Setup-{}", EFIVARS_DIR, SETUP_GUID), &bak);
    }
    let old_val = buf[f.off];
    buf[f.off] = *new_val;
    if let Err(e) = write_efivar("Setup", SETUP_GUID, attrs, &buf) {
        eprintln!("{}", e);
        return 1;
    }
    if f.key == "myasus-autoinstall" {
        if let Some((ma_attrs, _)) = read_efivar("MyasusAutoInstall", "607005d5-3f75-4b2e-98f0-85ba66797a3e") {
            let _ = write_efivar("MyasusAutoInstall", "607005d5-3f75-4b2e-98f0-85ba66797a3e", ma_attrs, &[*new_val]);
        }
    }
    println!("Updated Setup[{}] (+0x{:04x}): {} -> {} ({}) — takes effect on next reboot.", f.key, f.off, old_val, new_val, val_s);
    0
}

fn bios_backup(args: &[String]) -> i32 {
    let out = args.first().map(|s| s.as_str()).unwrap_or(BACKUP_DIR);
    if let Err(e) = fs::create_dir_all(out) {
        eprintln!("Failed creating {}: {}", out, e);
        return 1;
    }
    let targets = [
        ("Setup", SETUP_GUID),
        ("BootSetup", SETUP_GUID),
        ("NetworkSetup", SETUP_GUID),
        ("MyASUSStaticField", "607005d5-3f75-4b2e-98f0-85ba66797a3e"),
        ("MyasusAutoInstall", "607005d5-3f75-4b2e-98f0-85ba66797a3e"),
        ("EC_THERMAL_CAP", "882f8c2b-9646-435f-8de5-f208ff80c1bd"),
        ("BVVS", BVVS_GUID),
    ];
    let mut saved = 0;
    for (name, guid) in targets {
        let src = format!("{}/{}-{}", EFIVARS_DIR, name, guid);
        if Path::new(&src).exists() && fs::copy(&src, format!("{}/{}-{}.efivar", out, name, guid)).is_ok() {
            saved += 1;
        }
    }
    println!("Backed up {} UEFI variables to {}", saved, out);
    0
}

fn bios_flash(args: &[String]) -> i32 {
    if !is_root() {
        eprintln!("Must run as root to stage a UEFI capsule.");
        return 1;
    }
    let Some(cap_path) = args.first() else {
        eprintln!("Usage: a16-ctl bios flash <capsule>");
        return 1;
    };
    let Ok(data) = fs::read(cap_path) else {
        eprintln!("Failed to read {}", cap_path);
        return 1;
    };
    if data.len() < 28 {
        eprintln!("File too small to be a UEFI capsule.");
        return 1;
    }
    if data[0..16] != FMP_CAPSULE_GUID_LE {
        eprintln!("Unexpected capsule GUID (expected FMP capsule)");
        return 1;
    }
    let img_size = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
    if img_size != data.len() {
        eprintln!("Capsule header image size ({}) != file size ({})", img_size, data.len());
        return 1;
    }
    let head = &data[..data.len().min(4096)];
    let mut matched = None;
    for (_, fwc, _, _, _) in get_esrt() {
        if let Some(gle) = parse_guid_le(&fwc) {
            if head.windows(16).any(|w| w == gle) {
                matched = Some(fwc);
                break;
            }
        }
    }
    let Some(matched_fwc) = matched else {
        eprintln!("Refusing to stage: capsule does not match any ESRT fw_class on this machine.");
        return 1;
    };
    let osi_sup = read_efivar("OsIndicationsSupported", EFI_GLOBAL_GUID)
        .and_then(|(_, d)| if d.len() >= 8 { Some(u64::from_le_bytes(d[0..8].try_into().unwrap())) } else { None })
        .unwrap_or(0);
    if (osi_sup & 0x04) == 0 {
        eprintln!("UEFI firmware does not advertise Capsule-on-Disk support.");
        return 1;
    }
    let _ = fs::create_dir_all(CAPSULE_DIR);
    let dst = format!("{}/{}", CAPSULE_DIR, Path::new(cap_path).file_name().unwrap_or_default().to_string_lossy());
    if let Err(e) = fs::copy(cap_path, &dst) {
        eprintln!("Failed copying capsule: {}", e);
        return 1;
    }
    let cur = read_efivar("OsIndications", EFI_GLOBAL_GUID)
        .and_then(|(_, d)| if d.len() >= 8 { Some(u64::from_le_bytes(d[0..8].try_into().unwrap())) } else { None })
        .unwrap_or(0);
    let new_val = cur | 0x04;
    if let Err(e) = write_efivar("OsIndications", EFI_GLOBAL_GUID, 0x7, &new_val.to_le_bytes()) {
        eprintln!("{}", e);
        return 1;
    }
    println!("Staged verified FMP capsule -> {} (matched ESRT {}); OsIndications=0x{:x}", dst, matched_fwc, new_val);
    0
}

fn bios_enter() -> i32 {
    if !is_root() {
        eprintln!("Must run as root to reboot into UEFI setup.");
        return 1;
    }
    match Command::new("systemctl").args(["reboot", "--firmware-setup"]).status() {
        Ok(s) => s.code().unwrap_or(0),
        Err(e) => {
            eprintln!("Failed: {}", e);
            1
        }
    }
}

pub fn cmd_logo(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "status" => logo_status(),
        "verify" => logo_verify(rest),
        "set" => logo_set(rest),
        "reset" => logo_reset(),
        _ => {
            eprintln!("Unknown logo subcommand '{}'. Run: a16-ctl logo -h", sub);
            1
        }
    }
}

fn logo_status() -> i32 {
    println!("=== UEFI Custom Boot Logo Status ===");
    if let Ok(raw) = fs::read(LOGO_PATH) {
        match validate_zenbook_bmp(&raw) {
            Ok(info) => {
                println!("Logo file : {} ({}x{}, {} bytes, VALID)", LOGO_PATH, info.width, info.height, info.file_bytes);
                println!("SHA-256   : {}", info.sha256);
                if info.uniform_color {
                    println!("WARNING   : image is a single uniform color!");
                }
            }
            Err(e) => println!("Logo file : {} ({} bytes, INVALID: {})", LOGO_PATH, raw.len(), e),
        }
    } else {
        println!("Logo file : not installed (built-in ASUS GIF active)");
    }
    if let Some((_, bvvs)) = read_efivar("BVVS", BVVS_GUID) {
        if bvvs.len() >= 8 {
            let flags = u32::from_le_bytes(bvvs[0..4].try_into().unwrap());
            let lang_mask = u32::from_le_bytes(bvvs[4..8].try_into().unwrap());
            println!("BVVS var  : flags=0x{:x} (custom_logo={}), lang_mask=0x{:03x}", flags, if (flags & 1) != 0 { "ON" } else { "OFF" }, lang_mask);
            return 0;
        }
    }
    println!("BVVS var  : absent");
    0
}

fn logo_verify(args: &[String]) -> i32 {
    let path = args.first().map(|s| s.as_str()).unwrap_or(LOGO_PATH);
    let Ok(raw) = fs::read(path) else {
        eprintln!("File not found: {}", path);
        return 1;
    };
    match validate_zenbook_bmp(&raw) {
        Ok(info) => {
            println!("VALID UX3607OA BMP: {} ({}x{}, {} bytes, sha256={}, uniform={})", path, info.width, info.height, info.file_bytes, info.sha256, info.uniform_color);
            0
        }
        Err(e) => {
            eprintln!("INVALID BMP: {}", e);
            1
        }
    }
}

fn logo_set(args: &[String]) -> i32 {
    if !is_root() {
        eprintln!("Must run as root to install /boot/EFI/Logo/Logo.bmp.");
        return 1;
    }
    let mut img_path: Option<String> = None;
    let mut max_w: u32 = 640;
    let mut max_h: u32 = 480;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--max-width" if i + 1 < args.len() => {
                max_w = args[i + 1].parse().unwrap_or(640).min(640);
                i += 1;
            }
            "--max-height" if i + 1 < args.len() => {
                max_h = args[i + 1].parse().unwrap_or(480).min(480);
                i += 1;
            }
            other if img_path.is_none() => img_path = Some(other.to_string()),
            _ => {}
        }
        i += 1;
    }
    let Some(path) = img_path else {
        eprintln!("Usage: a16-ctl logo set <image> [--max-width 640] [--max-height 480]");
        return 1;
    };
    let img = match image::open(&path) {
        Ok(im) => im,
        Err(e) => {
            eprintln!("Failed to read image {}: {}", path, e);
            return 1;
        }
    };
    let (ow, oh) = (img.width(), img.height());
    let resized = if ow > max_w || oh > max_h {
        img.resize(max_w, max_h, FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    let stride = (w * 3 + 3) & !3;
    let raster_size = stride * h;
    let file_size = 54 + raster_size;

    let mut bmp = Vec::with_capacity(file_size);
    // 14-byte BITMAPFILEHEADER
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes());
    // 40-byte BITMAPINFOHEADER
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(w as i32).to_le_bytes());
    bmp.extend_from_slice(&(h as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&(raster_size as u32).to_le_bytes());
    bmp.extend_from_slice(&2835i32.to_le_bytes());
    bmp.extend_from_slice(&2835i32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());

    let pad = stride - w * 3;
    for y in (0..h).rev() {
        for x in 0..w {
            let px = rgba.get_pixel(x as u32, y as u32);
            let a = px[3] as u32;
            let r = ((px[0] as u32 * a) / 255) as u8;
            let g = ((px[1] as u32 * a) / 255) as u8;
            let b = ((px[2] as u32 * a) / 255) as u8;
            bmp.push(b);
            bmp.push(g);
            bmp.push(r);
        }
        for _ in 0..pad {
            bmp.push(0);
        }
    }

    let info = match validate_zenbook_bmp(&bmp) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Internal BMP validation failed: {}", e);
            return 1;
        }
    };
    if let Some(parent) = Path::new(LOGO_PATH).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(LOGO_PATH, &bmp) {
        eprintln!("Failed writing {}: {}", LOGO_PATH, e);
        return 1;
    }
    let mut bvvs = [0u8; 8];
    bvvs[0..4].copy_from_slice(&1u32.to_le_bytes());
    bvvs[4..8].copy_from_slice(&0x3FFu32.to_le_bytes());
    if let Err(e) = write_efivar("BVVS", BVVS_GUID, 0x7, &bvvs) {
        eprintln!("{}", e);
        return 1;
    }
    println!("Installed verified 24-bit BMP boot logo -> {}", LOGO_PATH);
    println!("  Dimensions : {}x{} ({} bytes)", info.width, info.height, info.file_bytes);
    println!("  SHA-256    : {}", info.sha256);
    println!("  BVVS NVRAM : flags=0x1 (ON), lang_mask=0x3ff (all 10 Setup languages preserved)");
    0
}

fn logo_reset() -> i32 {
    if !is_root() {
        eprintln!("Must run as root to reset boot logo.");
        return 1;
    }
    let rb = fs::remove_file(LOGO_PATH).is_ok();
    let rv = delete_efivar("BVVS", BVVS_GUID);
    println!("Reset boot logo: removed_bmp={}, removed_bvvs={} (restored built-in ASUS animation)", rb, rv);
    0
}
