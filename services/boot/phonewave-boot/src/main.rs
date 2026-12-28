//! phonewave-boot: the phone's kernel (boot) and init_boot updates, from
//! the list Denial signs on packages.denialwm.org. Packages asks it through
//! the denial-packages service; root runs it by hand the same way.

mod device;
mod fetch;
mod image;
mod index;
mod state;
mod tail;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use serde::Serialize;

use device::Phone;
use index::{BOOT, INIT_BOOT, Index, Release};
use state::{State, Trial};

const USAGE: &str = "usage: phonewave-boot status [--json]
       phonewave-boot check [--json]             (downloads the list and checks its signature)
       phonewave-boot flash boot|init_boot RELEASE [--json]
       phonewave-boot restore boot|init_boot [--json]
                                                 (writes back what the last update replaced)
       phonewave-boot accept [--wait]            (keeps the update on trial; --wait first waits
                                                 for Denial to run a minute on it)";

const INDEX: &str = "https://packages.denialwm.org/images/boot/index.json.asc";
const KEY: &str = "/usr/share/phonewave-system/denial-repo-key.asc";
/// For testing a list of one's own: `index=URL` and `key=FILE` lines.
const CONFIG: &str = "/etc/phonewave-boot.conf";
/// What the early userspace says about itself: the `key=value` lines of
/// the init_boot's /etc/init-boot-release.
const INIT_BOOT_RELEASE: &str = "/run/phonewave-boot/init-boot";
const LOCK: &str = "/run/phonewave-boot/lock";
/// How long Denial runs on an update before it is kept.
const PROVED: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let json = args.iter().any(|arg| arg == "--json");
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| !arg.starts_with("--"))
        .collect();
    let wait = args.iter().any(|arg| arg == "--wait");
    let mut out = Output { json, last: None };
    let result = match words.as_slice() {
        ["status"] => status(&mut out),
        ["check"] => check(&mut out),
        ["flash", part, release] => part_name(part).and_then(|part| flash(part, release, &mut out)),
        ["restore", part] => part_name(part).and_then(|part| restore(part, &mut out)),
        ["accept"] => accept(wait),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn part_name(part: &str) -> Result<&'static str, String> {
    match part {
        BOOT => Ok(BOOT),
        INIT_BOOT => Ok(INIT_BOOT),
        _ => Err(format!("{part}: only boot and init_boot")),
    }
}

/// Progress as JSON lines for the service, or as text.
struct Output {
    json: bool,
    last: Option<(&'static str, u32)>,
}

impl Output {
    /// `stage`: download, verify, save, write or check.
    fn progress(&mut self, stage: &'static str, percent: u32) {
        let shown = if self.json {
            percent
        } else {
            percent / 10 * 10
        };
        if self.last == Some((stage, shown)) {
            return;
        }
        self.last = Some((stage, shown));
        let mut stdout = std::io::stdout().lock();
        let _ = if self.json {
            writeln!(
                stdout,
                "{}",
                serde_json::json!({"stage": stage, "percent": percent})
            )
        } else {
            writeln!(stdout, "{stage} {shown}%")
        };
        let _ = stdout.flush();
    }
}

struct Config {
    index: String,
    key: PathBuf,
}

impl Config {
    fn read() -> Config {
        let mut config = Config {
            index: INDEX.into(),
            key: KEY.into(),
        };
        for line in fs::read_to_string(CONFIG).unwrap_or_default().lines() {
            match line.trim().split_once('=') {
                Some(("index", url)) => config.index = url.trim().into(),
                Some(("key", file)) => config.key = file.trim().into(),
                _ => {}
            }
        }
        config
    }
}

/// Held while a command changes anything: one at a time.
struct Lock {
    _file: fs::File,
}

fn lock() -> Result<Lock, String> {
    let path = Path::new(LOCK);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let file = fs::File::create(path).map_err(|error| format!("{LOCK}: {error}"))?;
    // SAFETY: a valid descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another phonewave-boot is changing the boot images".into());
    }
    Ok(Lock { _file: file })
}

#[derive(Serialize)]
struct Status {
    device: String,
    model: String,
    slot: String,
    kernel: String,
    built: String,
    /// "running" (this writes them), "bootloader" (only the bootloader's
    /// fastboot does), or empty while the phone is in no list it holds.
    writes: String,
    bootloader: bool,
    /// When the list it holds was signed; empty before the first check.
    checked: String,
    trial: String,
    trial_release: String,
    /// The partition the early userspace ended a trial of, empty when none:
    /// it wrote back the kept image, or found none sound to write
    /// (`restore_failed`) and left the update.
    restored: String,
    restored_release: String,
    restore_failed: bool,
    parts: Vec<PartStatus>,
}

#[derive(Serialize)]
struct PartStatus {
    name: String,
    /// The release the partition holds; empty when it is none of the list's.
    installed: String,
    /// The release of the image kept to go back to; empty when it was none
    /// of the list's.
    previous: String,
    /// An image other than the installed one is kept to go back to.
    kept: bool,
    /// The release newer than the installed one; empty when none is.
    update: String,
    releases: Vec<ReleaseStatus>,
}

#[derive(Serialize)]
struct ReleaseStatus {
    id: String,
    date: String,
    version: String,
    note: String,
    /// What it downloads, compressed.
    download: u64,
}

fn read_index(state: &State) -> Option<Index> {
    Index::parse(&fs::read(state.index()).ok()?).ok()
}

fn init_boot_release() -> BTreeMap<String, String> {
    fs::read_to_string(INIT_BOOT_RELEASE)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn gather(phone: &Phone, state: &State) -> Result<Status, String> {
    let index = read_index(state);
    let device = index
        .as_ref()
        .and_then(|index| index.devices.get(&phone.codename));
    let parts: Vec<String> = match device {
        Some(device) => device.partitions.clone(),
        None => [BOOT, INIT_BOOT]
            .into_iter()
            .filter(|part| phone.partition(part).is_ok())
            .map(str::to_owned)
            .collect(),
    };
    let init_release = init_boot_release();
    let restored = state.restored();
    let mut statuses = Vec::new();
    for part in &parts {
        let partition = phone.partition(part)?;
        let releases: &[Release] = index
            .as_ref()
            .and_then(|index| index.releases(&phone.codename, part))
            .unwrap_or(&[]);
        let mut sizes: Vec<u64> = releases.iter().map(|release| release.size).collect();
        sizes.push(partition.size);
        let hashes = image::hash_prefixes(&partition.dev, &sizes)
            .map_err(|error| format!("reading {}: {error}", partition.name))?;
        let installed = releases
            .iter()
            .find(|release| hashes.get(&release.size) == Some(&release.sha256));
        let whole = hashes.get(&partition.size).cloned().unwrap_or_default();
        let kept = state.previous(part);
        let built = if part == BOOT {
            phone.built.clone()
        } else {
            init_release.get("date").cloned().unwrap_or_default()
        };
        statuses.push(PartStatus {
            name: part.clone(),
            installed: installed.map(|r| r.id.clone()).unwrap_or_default(),
            previous: kept.as_ref().map(|(_, r)| r.clone()).unwrap_or_default(),
            kept: kept.is_some_and(|(hash, _)| hash != whole),
            // A release the phone put back after it failed to start is not
            // offered again; it stays among the releases, and the next one is.
            update: index::newer(releases, installed, &built)
                .filter(|r| {
                    !restored
                        .as_ref()
                        .is_some_and(|t| t.part == *part && t.release == r.id)
                })
                .map(|r| r.id.clone())
                .unwrap_or_default(),
            releases: releases
                .iter()
                .map(|r| ReleaseStatus {
                    id: r.id.clone(),
                    date: r.date.clone(),
                    version: r.version.clone(),
                    note: r.note.clone(),
                    download: r.packed_size,
                })
                .collect(),
        });
    }
    let trial = state.trial();
    Ok(Status {
        device: phone.codename.clone(),
        model: device
            .map(|d| d.model.clone())
            .unwrap_or_else(|| phone.model.clone()),
        slot: phone.slot.clone(),
        kernel: phone.kernel.clone(),
        built: phone.built.clone(),
        writes: match device {
            Some(d) if d.running => "running".into(),
            Some(_) => "bootloader".into(),
            None => String::new(),
        },
        bootloader: device.is_some_and(|d| d.bootloader),
        checked: index.map(|i| i.signed).unwrap_or_default(),
        trial: trial.as_ref().map(|t| t.part.clone()).unwrap_or_default(),
        trial_release: trial.map(|t| t.release).unwrap_or_default(),
        restored: restored
            .as_ref()
            .map(|t| t.part.clone())
            .unwrap_or_default(),
        restore_failed: restored.as_ref().is_some_and(|t| t.failed),
        restored_release: restored.map(|t| t.release).unwrap_or_default(),
        parts: statuses,
    })
}

fn print_status(status: &Status, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string(status).expect("plain data serializes")
        );
        return;
    }
    println!("{} ({}), slot {}", status.model, status.device, status.slot);
    println!("kernel {} built {}", status.kernel, status.built);
    match status.writes.as_str() {
        "running" => println!("updates are written from the running system"),
        "bootloader" => println!("updates are written only from the bootloader's fastboot"),
        _ => println!("not in the list this phone holds: phonewave-boot check"),
    }
    for part in &status.parts {
        let installed = if part.installed.is_empty() {
            "not a published release"
        } else {
            &part.installed
        };
        println!("{}: {installed}", part.name);
        if !part.update.is_empty() {
            println!("  update: {}", part.update);
        }
        if part.kept {
            let previous = if part.previous.is_empty() {
                "unpublished"
            } else {
                &part.previous
            };
            println!("  kept to go back to: {previous}");
        }
        for release in &part.releases {
            println!("  {} {} {}", release.id, release.date, release.note);
        }
    }
    if !status.trial.is_empty() {
        println!(
            "on trial: {} {}, kept once Denial runs a minute after a restart",
            status.trial, status.trial_release
        );
    }
    if status.restore_failed {
        println!(
            "{} {} did not start {} times, and no sound image was kept to put back",
            status.restored,
            status.restored_release,
            state::TRIES
        );
    } else if !status.restored.is_empty() {
        println!(
            "{} {} did not start {} times; the previous image was put back",
            status.restored,
            status.restored_release,
            state::TRIES
        );
    }
}

fn status(out: &mut Output) -> Result<(), String> {
    let phone = Phone::read()?;
    let status = gather(&phone, &State::system())?;
    print_status(&status, out.json);
    Ok(())
}

fn check(out: &mut Output) -> Result<(), String> {
    let _lock = lock()?;
    let config = Config::read();
    let state = State::system();
    let signed = fetch::fetch(&config.index)?;
    let text = fetch::verify(&signed, &config.key, &state.staged())?;
    let index = Index::parse(&text)?;
    if let Some(held) = read_index(&state)
        && index.signed < held.signed
    {
        return Err(format!(
            "the list from {} is older than the one this phone holds ({}): nothing was changed",
            index.signed, held.signed
        ));
    }
    state::write_synced(
        &state.index(),
        std::str::from_utf8(&text).map_err(|_| "the list is not text")?,
    )?;
    // Leftovers of a download that never finished.
    if let Ok(entries) = fs::read_dir(state.staged()) {
        for entry in entries.flatten() {
            let _ = fs::remove_file(entry.path());
        }
    }
    status(out)
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_owned())
        .unwrap_or_default()
}

fn free_space(dir: &Path) -> u64 {
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return 0;
    };
    // SAFETY: statvfs is plain data; the path is a valid C string.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(path.as_ptr(), &mut stat) != 0 {
            return 0;
        }
        stat.f_bavail as u64 * stat.f_frsize as u64
    }
}

fn flash(part: &'static str, wanted: &str, out: &mut Output) -> Result<(), String> {
    let _lock = lock()?;
    let config = Config::read();
    let state = State::system();
    let phone = Phone::read()?;
    let index = read_index(&state).ok_or("no list yet: check for updates first")?;
    let device = index
        .devices
        .get(&phone.codename)
        .ok_or_else(|| format!("the list has nothing for {}", phone.codename))?;
    if !device.running {
        return Err(format!(
            "{} takes boot images only from its bootloader's fastboot",
            device.model
        ));
    }
    let release = index
        .releases(&phone.codename, part)
        .and_then(|releases| releases.iter().find(|release| release.id == wanted))
        .ok_or_else(|| format!("the list has no {part} {wanted} for {}", phone.codename))?
        .clone();
    if let Some(trial) = state.trial() {
        return Err(format!(
            "{} {} has not proved itself yet: restart the phone first, or go back",
            trial.part, trial.release
        ));
    }
    let partition = phone.partition(part)?;
    if release.size > partition.size {
        return Err(format!(
            "{} is larger than {} ({} > {} bytes)",
            release.id, partition.name, release.size, partition.size
        ));
    }
    let installed = image::hash_prefixes(&partition.dev, &[release.size, partition.size])
        .map_err(|error| format!("reading {}: {error}", partition.name))?;
    if installed.get(&release.size) == Some(&release.sha256) {
        return Err(format!("{} already holds {}", partition.name, release.id));
    }
    let staged = state.staged();
    fs::create_dir_all(&staged).map_err(|error| format!("{}: {error}", staged.display()))?;
    let needed = release.packed_size + release.size + partition.size;
    if free_space(&staged) < needed + (256 << 20) {
        return Err(format!(
            "{} MiB free space are needed for the update",
            (needed >> 20) + 256
        ));
    }

    // Downloaded and checked before anything is written.
    let packed = staged.join(format!("{part}-{}.img.zst", release.id));
    let unpacked = staged.join(format!("{part}-{}.img", release.id));
    let cleanup = || {
        let _ = fs::remove_file(&packed);
        let _ = fs::remove_file(&unpacked);
    };
    let url = index::file_url(&config.index, &release.file);
    fetch::download(&url, &packed, release.packed_size, &mut |p| {
        out.progress("download", p)
    })
    .inspect_err(|_| cleanup())?;
    out.progress("verify", 0);
    let checked = (|| {
        let (size, hash) = image::hash_file(&packed).map_err(|e| e.to_string())?;
        if size != release.packed_size || hash != release.packed_sha256 {
            return Err(format!(
                "the download of {} does not match the list",
                release.id
            ));
        }
        let status = std::process::Command::new("zstd")
            .args(["--quiet", "--force", "--decompress"])
            .arg(&packed)
            .arg("-o")
            .arg(&unpacked)
            .status()
            .map_err(|error| format!("zstd: {error}"))?;
        let _ = fs::remove_file(&packed);
        if !status.success() {
            return Err(format!("unpacking {} failed", release.id));
        }
        let (size, hash) = image::hash_file(&unpacked).map_err(|e| e.to_string())?;
        if size != release.size || hash != release.sha256 {
            return Err(format!("{} unpacked does not match the list", release.id));
        }
        if !image::is_boot_image(&unpacked).map_err(|e| e.to_string())? {
            return Err(format!("{} is no boot image", release.id));
        }
        Ok(())
    })();
    out.progress("verify", 100);
    checked.inspect_err(|_| cleanup())?;

    // What the partition holds now, kept whole to go back to.
    out.progress("save", 0);
    let previous_release = index
        .releases(&phone.codename, part)
        .unwrap_or(&[])
        .iter()
        .find(|r| installed.get(&r.size) == Some(&r.sha256))
        .map(|r| r.id.clone())
        .unwrap_or_default();
    let previous = state.previous_image(part);
    let previous_dir = previous.parent().expect("previous/ has a parent");
    fs::create_dir_all(previous_dir).map_err(|error| error.to_string())?;
    let partial = previous.with_extension("img.partial");
    let previous_hash = image::copy_out(&partition.dev, partition.size, &partial)
        .map_err(|error| format!("keeping {}: {error}", partition.name))
        .inspect_err(|_| cleanup())?;
    if Some(&previous_hash) != installed.get(&partition.size) {
        let _ = fs::remove_file(&partial);
        cleanup();
        return Err(format!(
            "{} changed while it was read: nothing was written",
            partition.name
        ));
    }
    state
        .keep_previous(part, &previous_hash, &previous_release)
        .inspect_err(|_| cleanup())?;
    out.progress("save", 100);

    // On trial before the first byte: a start that never reaches Denial
    // counts, and three put the kept image back.
    state.forget_restored()?;
    state
        .start_trial(&Trial {
            part: part.into(),
            release: release.id.clone(),
            sha256: release.sha256.clone(),
            boot: boot_id(),
            tries: 0,
            failed: false,
        })
        .inspect_err(|_| cleanup())?;
    let written = write(&phone, &unpacked, &partition, &mut |p| {
        out.progress("write", p)
    });
    cleanup();
    out.progress("check", 0);
    let landed = written.and_then(|()| {
        let hash = image::hash_device(&partition.dev, release.size)
            .map_err(|error| format!("reading {} back: {error}", partition.name))?;
        if hash == release.sha256 {
            Ok(())
        } else {
            Err(format!("{} reads back different", partition.name))
        }
    });
    if let Err(error) = landed {
        // The kept image goes straight back.
        let back = write_back(&phone, &state, part, &partition);
        let _ = state.end_trial();
        return Err(match back {
            Ok(()) => format!("{error}; the previous image was written back"),
            Err(back) => format!("{error}; writing the previous image back failed too: {back}"),
        });
    }
    out.progress("check", 100);
    if !out.json {
        println!(
            "{} holds {}; it starts with the next restart",
            partition.name, release.id
        );
    }
    Ok(())
}

/// Writes `image` over `partition`. The running system keeps its boot image
/// tail; when that fails the write goes on, since it may be what repairs the
/// phone, and a restart brings the tail back.
fn write(
    phone: &Phone,
    image: &Path,
    partition: &device::Partition,
    progress: &mut dyn FnMut(u32),
) -> Result<(), String> {
    if let Err(error) = tail::keep(&phone.kernel, &partition.dev) {
        eprintln!(
            "the running kernel's files could not be kept ({error}): \
             fingerprint and Wi-Fi may stop until the phone restarts"
        );
    }
    image::write_partition(image, &partition.dev, progress)
        .map_err(|error| format!("writing {}: {error}", partition.name))
}

/// Writes the kept image of `part` back, after checking it is what was
/// kept, and reads it back.
fn write_back(
    phone: &Phone,
    state: &State,
    part: &str,
    partition: &device::Partition,
) -> Result<(), String> {
    let (hash, _) = state
        .previous(part)
        .ok_or_else(|| format!("no image of {part} is kept"))?;
    let kept = state.previous_image(part);
    let (size, actual) = image::hash_file(&kept).map_err(|error| error.to_string())?;
    if actual != hash || size > partition.size {
        return Err(format!("the kept {part} image is damaged"));
    }
    write(phone, &kept, partition, &mut |_| {})?;
    let back = image::hash_device(&partition.dev, size)
        .map_err(|error| format!("reading {} back: {error}", partition.name))?;
    if back != hash {
        return Err(format!("{} reads back different", partition.name));
    }
    Ok(())
}

fn restore(part: &'static str, out: &mut Output) -> Result<(), String> {
    let _lock = lock()?;
    let state = State::system();
    let phone = Phone::read()?;
    if let Some(index) = read_index(&state)
        && let Some(device) = index.devices.get(&phone.codename)
        && !device.running
    {
        return Err(format!(
            "{} takes boot images only from its bootloader's fastboot",
            device.model
        ));
    }
    let partition = phone.partition(part)?;
    let (hash, release) = state
        .previous(part)
        .ok_or_else(|| format!("no image of {part} is kept to go back to"))?;
    let now = image::hash_device(&partition.dev, partition.size)
        .map_err(|error| format!("reading {}: {error}", partition.name))?;
    if now == hash {
        return Err(format!("{} already holds the kept image", partition.name));
    }
    out.progress("write", 0);
    write_back(&phone, &state, part, &partition)?;
    out.progress("check", 100);
    state.end_trial()?;
    state.forget_restored()?;
    if !out.json {
        let release = if release.is_empty() {
            "the kept image".to_owned()
        } else {
            release
        };
        println!(
            "{} holds {release} again; it starts with the next restart",
            partition.name
        );
    }
    Ok(())
}

/// How long the oldest of this boot's Denial processes has run.
fn denial_running() -> Option<Duration> {
    let uptime: f64 = fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|entry| {
            entry.file_name().to_str()?.parse::<u32>().ok()?;
            let dir = entry.path();
            if fs::read_to_string(dir.join("comm")).ok()?.trim() != "deniald" {
                return None;
            }
            // The start time is the 22nd field, after the command in
            // parentheses.
            let stat = fs::read_to_string(dir.join("stat")).ok()?;
            let after = &stat[stat.rfind(')')? + 2..];
            let start: f64 = after.split_whitespace().nth(19)?.parse().ok()?;
            Some(Duration::from_secs_f64((uptime - start / ticks).max(0.0)))
        })
        .max()
}

fn accept(wait: bool) -> Result<(), String> {
    let state = State::system();
    let Some(trial) = state.trial() else {
        println!("nothing on trial");
        return Ok(());
    };
    if trial.boot == boot_id() {
        println!(
            "{} {} was written in this boot: it is kept once Denial runs a minute after a restart",
            trial.part, trial.release
        );
        return Ok(());
    }
    if wait {
        while denial_running().is_none_or(|running| running < PROVED) {
            thread::sleep(Duration::from_secs(5));
        }
    }
    let _lock = lock()?;
    // Written over meanwhile: that update ends its own trial.
    if state.trial().as_ref() != Some(&trial) {
        return Ok(());
    }
    state.end_trial()?;
    println!(
        "{} {} started Denial: kept",
        trial.part,
        if trial.release.is_empty() {
            "update"
        } else {
            &trial.release
        }
    );
    Ok(())
}
