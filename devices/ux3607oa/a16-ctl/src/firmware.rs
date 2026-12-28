use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::sys::run_capture;

const DEFAULT_FW_DEST: &str = "/lib/firmware/qcom/glymur/ASUSTeK/UX3607OA";
const DEFAULT_ICC_DEST: &str = "/usr/share/color/icc/colord";

const LOOSE_FIRMWARE_FILES: &[&str] = &[
    "qcadsp8480.mbn",
    "adsp_dtbs.elf",
    "adspr.jsn",
    "adsps.jsn",
    "adspua.jsn",
    "qccdsp8480.mbn",
    "cdsp_dtbs.elf",
    "cdspr.jsn",
    "soccp.mbn",
    "soccp_dtb.mbn",
    "soccpr.jsn",
    "qcvss8480.mbn",
    "qcdxkmsuc8480.mbn",
    "qcav1e8480.mbn",
    "CAMERA_ICP.mbn",
    "evass.mbn",
];

const STATUS_REQUIRED: &[(&str, &str)] = &[
    ("qcadsp8480.mbn", "ADSP (audio + sensors)"),
    ("adsp_dtbs.elf", "ADSP device tree"),
    ("qccdsp8480.mbn", "CDSP (Hexagon NPU)"),
    ("cdsp_dtbs.elf", "CDSP device tree"),
    ("qcvss8480.mbn", "Video (Iris)"),
    ("qcdxkmsuc8480.mbn", "GPU zap shader"),
    ("usb4-router-legacy.bin", "USB4 Port 0 router MCU"),
    ("usb4-router-v2.bin", "USB4v2 Port 1 router MCU"),
];

const ICC_PROFILE_NAME: &str = "UX3607OA_QCOM_834C422C.icm";
const USB4_DRIVER_NAME: &str = "qcusb4filter8480.sys";

fn sha256_short(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    let digest = h.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

fn read_le_u32(data: &[u8], off: usize) -> Option<u32> {
    let slice = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Scan a Qualcomm USB4 Windows filter driver binary for embedded `qcom_usb4_fw`
/// record streams (`(u32 ram_addr, u32 word_count, u32 words[])`).
///
/// Legacy router firmware places its second record at RAM offset `0x8000`;
/// USB4v2 router firmware places its second record at RAM offset `0xa000`.
/// When multiple silicon-revision blobs are present, pick the largest (latest rev).
pub fn extract_usb4_blobs(sys_data: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut best_legacy: Option<Vec<u8>> = None;
    let mut best_v2: Option<Vec<u8>> = None;

    if sys_data.len() < 16 {
        return (None, None);
    }

    let mut off = 0usize;
    while off + 16 <= sys_data.len() {
        let Some(addr0) = read_le_u32(sys_data, off) else { break };
        let Some(nw0) = read_le_u32(sys_data, off + 4) else { break };

        if addr0 == 0 && (4000..=15000).contains(&nw0) {
            let mut cur = off;
            let mut recs: Vec<(u32, u32)> = Vec::new();
            let mut max_end: u32 = 0;
            let mut valid = true;

            while cur + 8 <= sys_data.len() && recs.len() < 16 {
                let a = read_le_u32(sys_data, cur).unwrap();
                let nw = read_le_u32(sys_data, cur + 4).unwrap();
                let nb = match nw.checked_mul(4) {
                    Some(v) if nw > 0 => v,
                    _ => break,
                };
                let end_ram = match a.checked_add(nb) {
                    Some(v) if v <= 0x10000 => v,
                    _ => break,
                };
                if cur + 8 + (nb as usize) > sys_data.len() {
                    break;
                }
                if !recs.is_empty() && a < max_end {
                    break;
                }
                let sample_len = 64usize.min(nb as usize);
                if sys_data[cur + 8..cur + 8 + sample_len].iter().all(|&b| b == 0) {
                    valid = false;
                    break;
                }
                recs.push((a, nw));
                max_end = end_ram;
                cur += 8 + (nb as usize);
            }

            if valid && recs.len() >= 2 {
                let blob_len = cur - off;
                if blob_len >= 30_000 {
                    let second_addr = recs[1].0;
                    if second_addr == 0x8000 {
                        if best_legacy.as_ref().map(|b| b.len()).unwrap_or(0) < blob_len {
                            best_legacy = Some(sys_data[off..cur].to_vec());
                        }
                    } else if second_addr == 0xa000 {
                        if best_v2.as_ref().map(|b| b.len()).unwrap_or(0) < blob_len {
                            best_v2 = Some(sys_data[off..cur].to_vec());
                        }
                    }
                }
            }
        }
        off += 4;
    }

    (best_legacy, best_v2)
}

fn collect_files(root: &Path, wanted_lower: &HashMap<String, &str>, found: &mut HashMap<String, PathBuf>) {
    let Ok(rd) = fs::read_dir(root) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_files(&path, wanted_lower, found);
        } else if ft.is_file() {
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if let Some(&canonical) = wanted_lower.get(&fname) {
                let replace = match found.get(canonical) {
                    None => true,
                    Some(prev) => {
                        let prev_m = fs::metadata(prev).and_then(|m| m.modified()).ok();
                        let cur_m = fs::metadata(&path).and_then(|m| m.modified()).ok();
                        cur_m > prev_m
                    }
                };
                if replace {
                    found.insert(canonical.to_string(), path);
                }
            }
        }
    }
}

struct AutoMount {
    path: PathBuf,
    we_mounted: bool,
}

impl Drop for AutoMount {
    fn drop(&mut self) {
        if self.we_mounted {
            let _ = Command::new("umount")
                .arg(&self.path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn find_windows_source() -> Result<AutoMount, String> {
    let (rc, out, _) = run_capture("lsblk", &["-nrpo", "NAME,FSTYPE,MOUNTPOINT"]);
    if rc != 0 {
        return Err("Failed running lsblk; pass a source directory explicitly.".to_string());
    }

    let mut ntfs_parts: Vec<(String, Option<String>)> = Vec::new();
    for line in out.lines() {
        let mut parts = line.splitn(3, ' ');
        let Some(dev) = parts.next() else { continue };
        let Some(fstype) = parts.next() else { continue };
        let mnt = parts.next().map(|s| s.trim()).filter(|s| !s.is_empty());
        if fstype.eq_ignore_ascii_case("ntfs") {
            ntfs_parts.push((dev.to_string(), mnt.map(|s| s.to_string())));
        }
    }

    if ntfs_parts.is_empty() {
        return Err(
            "No NTFS Windows partition found. Pass a mounted Windows path or ASUS driver directory."
                .to_string(),
        );
    }

    // Check already-mounted NTFS partitions first.
    for (_, mnt) in &ntfs_parts {
        if let Some(m) = mnt {
            let ds = Path::new(m).join("Windows/System32/DriverStore/FileRepository");
            if ds.is_dir() {
                return Ok(AutoMount {
                    path: ds,
                    we_mounted: false,
                });
            }
        }
    }

    // Try read-only mounting unmounted NTFS partitions.
    for (idx, (dev, mnt)) in ntfs_parts.iter().enumerate() {
        if mnt.is_some() {
            continue;
        }
        let tmp = PathBuf::from(format!("/tmp/a16-win-fw-{}", idx));
        let _ = fs::create_dir_all(&tmp);
        let st = Command::new("mount")
            .args(["-o", "ro", dev])
            .arg(&tmp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if st.map(|s| s.success()).unwrap_or(false) {
            let ds = tmp.join("Windows/System32/DriverStore/FileRepository");
            if ds.is_dir() {
                println!("Mounted Windows partition {} read-only at {}", dev, tmp.display());
                return Ok(AutoMount {
                    path: tmp,
                    we_mounted: true,
                });
            }
            let _ = Command::new("umount")
                .arg(&tmp)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir(&tmp);
    }

    Err(
        "Found NTFS partition(s), but none contained Windows/System32/DriverStore/FileRepository (run as root or mount manually)."
            .to_string(),
    )
}

fn resolve_search_root(p: &Path) -> PathBuf {
    let ds = p.join("Windows/System32/DriverStore/FileRepository");
    if ds.is_dir() {
        return ds;
    }
    p.to_path_buf()
}

fn cmd_firmware_status(dest: &Path) -> i32 {
    println!("Firmware directory: {}", dest.display());
    let mut missing = 0usize;
    for (name, desc) in STATUS_REQUIRED {
        let p = dest.join(name);
        match fs::metadata(&p) {
            Ok(m) => println!("  [OK]   {:<26} ({:>8} B)  {}", name, m.len(), desc),
            Err(_) => {
                println!("  [MISS] {:<26}               {}", name, desc);
                missing += 1;
            }
        }
    }
    if missing == 0 {
        println!("All core UX3607OA firmware files are present.");
        0
    } else {
        println!(
            "{} file(s) missing. Run: sudo a16-ctl firmware extract [windows-mount-or-bsp-dir]",
            missing
        );
        1
    }
}

fn cmd_firmware_extract(source: Option<&Path>, dest: &Path) -> i32 {
    let _auto_mount;
    let search_root = if let Some(src) = source {
        if !src.exists() {
            eprintln!("Source path does not exist: {}", src.display());
            return 1;
        }
        resolve_search_root(src)
    } else {
        match find_windows_source() {
            Ok(am) => {
                let r = resolve_search_root(&am.path);
                _auto_mount = am;
                r
            }
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        }
    };

    if let Err(e) = fs::create_dir_all(dest) {
        eprintln!("Failed creating {}: {}", dest.display(), e);
        return 1;
    }

    let mut wanted_lower: HashMap<String, &str> = HashMap::new();
    for &name in LOOSE_FIRMWARE_FILES {
        wanted_lower.insert(name.to_ascii_lowercase(), name);
    }
    wanted_lower.insert(ICC_PROFILE_NAME.to_ascii_lowercase(), ICC_PROFILE_NAME);
    wanted_lower.insert(USB4_DRIVER_NAME.to_string(), USB4_DRIVER_NAME);

    println!("Scanning {} ...", search_root.display());
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    collect_files(&search_root, &wanted_lower, &mut found);

    let mut extracted = 0usize;
    for &name in LOOSE_FIRMWARE_FILES {
        if let Some(src_file) = found.get(name) {
            let out_path = dest.join(name);
            match fs::read(src_file).and_then(|bytes| {
                fs::write(&out_path, &bytes)?;
                Ok(bytes)
            }) {
                Ok(bytes) => {
                    println!(
                        "  [OK]   {:<26} {:>9} B  sha256:{}..",
                        name,
                        bytes.len(),
                        sha256_short(&bytes)
                    );
                    extracted += 1;
                }
                Err(e) => eprintln!("  [ERR]  {}: {}", name, e),
            }
        }
    }

    if let Some(icc_src) = found.get(ICC_PROFILE_NAME) {
        let icc_out = if dest == Path::new(DEFAULT_FW_DEST) {
            let _ = fs::create_dir_all(DEFAULT_ICC_DEST);
            Path::new(DEFAULT_ICC_DEST).join(ICC_PROFILE_NAME)
        } else {
            dest.join(ICC_PROFILE_NAME)
        };
        if let Ok(bytes) = fs::read(icc_src) {
            if fs::write(&icc_out, &bytes).is_ok() {
                println!(
                    "  [OK]   {:<26} {:>9} B  -> {}",
                    ICC_PROFILE_NAME,
                    bytes.len(),
                    icc_out.display()
                );
                extracted += 1;
            }
        }
    }

    if let Some(sys_src) = found.get(USB4_DRIVER_NAME) {
        match fs::read(sys_src) {
            Ok(sys_bytes) => {
                let (legacy, v2) = extract_usb4_blobs(&sys_bytes);
                for (fname, blob) in [
                    ("usb4-router-legacy.bin", legacy),
                    ("usb4-router-v2.bin", v2),
                ] {
                    if let Some(bytes) = blob {
                        let out_path = dest.join(fname);
                        match fs::write(&out_path, &bytes) {
                            Ok(()) => {
                                println!(
                                    "  [OK]   {:<26} {:>9} B  sha256:{}.. (from QcUsb4Filter8480.sys)",
                                    fname,
                                    bytes.len(),
                                    sha256_short(&bytes)
                                );
                                extracted += 1;
                            }
                            Err(e) => eprintln!("  [ERR]  {}: {}", fname, e),
                        }
                    } else {
                        eprintln!("  [WARN] {} not found inside {}", fname, sys_src.display());
                    }
                }
            }
            Err(e) => eprintln!("  [ERR]  Failed reading {}: {}", sys_src.display(), e),
        }
    } else {
        println!("  [WARN] QcUsb4Filter8480.sys not found; USB4 router firmware skipped.");
    }

    println!("Extracted {} file(s) into {}", extracted, dest.display());
    if extracted == 0 {
        eprintln!("No UX3607OA firmware files found under {}", search_root.display());
        return 1;
    }
    0
}

pub fn cmd_firmware(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let mut dest = PathBuf::from(DEFAULT_FW_DEST);
    let mut source: Option<PathBuf> = None;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dest" | "-d" => {
                if let Some(v) = args.get(i + 1) {
                    dest = PathBuf::from(v);
                    i += 2;
                    continue;
                } else {
                    eprintln!("Missing value for {}", args[i]);
                    return 1;
                }
            }
            other => {
                if source.is_none() {
                    source = Some(PathBuf::from(other));
                }
                i += 1;
            }
        }
    }

    match sub {
        "status" => cmd_firmware_status(&dest),
        "extract" => cmd_firmware_extract(source.as_deref(), &dest),
        _ => {
            eprintln!("Usage: a16-ctl firmware <status|extract [SOURCE]> [--dest DIR]");
            1
        }
    }
}
