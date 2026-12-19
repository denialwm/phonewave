//! Moves a plain folder under the key without losing a byte: a copy into an
//! encrypted sibling, a check of every file against the original, one atomic
//! swap, and the original kept beside it until `finish`.
//!
//! For `D`: `D.encrypting` is the copy being made, `D.plain` the original
//! after the swap. A run stopped anywhere leaves `D` whole, and the next run
//! picks up where it stopped.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::fscrypt::{self, IDENTIFIER_SIZE};
use crate::mount_point;
use crate::store::State;

/// Room left on the filesystem after the copy.
const SPARE_BYTES: u64 = 512 << 20;

fn sibling(directory: &Path, suffix: &str) -> PathBuf {
    let mut name = directory.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    directory.with_file_name(name)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let (a, b) = (c_path(a)?, c_path(b)?);
    // SAFETY: two NUL-terminated paths; renameat2 takes scalar arguments otherwise.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn sync_parent(path: &Path) -> io::Result<()> {
    File::open(path.parent().unwrap_or(Path::new("/")))?.sync_all()
}

fn sync_filesystem(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: a valid descriptor.
    if unsafe { libc::syncfs(std::os::fd::AsRawFd::as_raw_fd(&file)) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The folder as given, checked: absolute, a real folder, not a mount point,
/// on a filesystem that has the key.
fn checked(directory: &Path, state: &State) -> io::Result<(PathBuf, [u8; IDENTIFIER_SIZE])> {
    let directory = fs::canonicalize(directory)?;
    if directory.parent().is_none() || !fs::symlink_metadata(&directory)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a folder below /",
        ));
    }
    let filesystem = mount_point(&directory)?;
    if filesystem == directory {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a mount point"));
    }
    if !state
        .filesystems
        .iter()
        .any(|known| fs::canonicalize(known).is_ok_and(|known| known == filesystem))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{} is not on a filesystem the key covers",
                directory.display()
            ),
        ));
    }
    let identifier = state.identifier()?;
    if !fscrypt::key_present(&filesystem, &identifier)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the key is locked: unlock first",
        ));
    }
    Ok((directory, identifier))
}

/// A process with a file, folder or mapping inside the folder.
struct User {
    pid: u32,
    command: String,
    unit: Option<String>,
}

fn inside(path: &[u8], directory: &[u8]) -> bool {
    path.starts_with(directory) && (path.len() == directory.len() || path[directory.len()] == b'/')
}

/// The unit of a process: the first service or scope in its cgroup path.
fn unit(pid: u32) -> Option<String> {
    let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    path.split('/')
        .find(|part| part.ends_with(".service") || part.ends_with(".scope"))
        .map(str::to_owned)
}

fn output(program: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(program).args(arguments).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The service that opened a login session with PAM, such as a phone's
/// `denial.service` with `PAMName=login`: its processes live in the
/// session's scope, and the service's main process leads the session. A
/// session nobody's service leads, such as a shell over SSH, has none.
fn session_service(scope: &str) -> Option<String> {
    let session = scope.strip_prefix("session-")?.strip_suffix(".scope")?;
    let leader = output(
        "loginctl",
        &["show-session", session, "--property=Leader", "--value"],
    )?;
    let leader = leader.trim();
    let services = output(
        "systemctl",
        &[
            "list-units",
            "--type=service",
            "--state=active",
            "--no-legend",
            "--plain",
        ],
    )?;
    let names: Vec<&str> = services
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let mut arguments = vec!["show", "--property=Id", "--property=MainPID"];
    arguments.extend(&names);
    let shown = output("systemctl", &arguments)?;
    shown.split("\n\n").find_map(|block| {
        let mut id = None;
        let mut main = None;
        for line in block.lines() {
            if let Some(value) = line.strip_prefix("Id=") {
                id = Some(value);
            } else if let Some(value) = line.strip_prefix("MainPID=") {
                main = Some(value);
            }
        }
        (main == Some(leader) && leader != "0")
            .then(|| id.map(str::to_owned))
            .flatten()
    })
}

/// A folder as the processes' mount tables name it: its filesystem's device
/// and its path inside that filesystem.
struct Target {
    path: Vec<u8>,
    device: String,
    relative: Vec<u8>,
}

impl Target {
    fn of(directory: &Path) -> io::Result<Self> {
        let device = fs::metadata(directory)?.dev();
        let filesystem = mount_point(directory)?;
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let root = mounts
            .lines()
            .map(|line| line.split(' ').collect::<Vec<_>>())
            .rfind(|fields| fields.len() > 4 && Path::new(fields[4]) == filesystem)
            .map(|fields| fields[3].to_owned())
            .ok_or_else(|| io::Error::other("the folder's mount is not in the mount table"))?;
        let below = directory
            .strip_prefix(&filesystem)
            .map_err(io::Error::other)?;
        Ok(Self {
            path: directory.as_os_str().as_bytes().to_vec(),
            device: format!("{}:{}", libc::major(device), libc::minor(device)),
            relative: Path::new(&root).join(below).into_os_string().into_vec(),
        })
    }

    /// Whether a mount table holds a mount of the folder or of something in it.
    fn mounted_in(&self, mountinfo: &[u8]) -> bool {
        mountinfo.split(|&byte| byte == b'\n').any(|line| {
            let mut fields = line.split(|&byte| byte == b' ').skip(2);
            fields.next() == Some(self.device.as_bytes())
                && fields
                    .next()
                    .is_some_and(|root| inside(root, &self.relative))
        })
    }
}

/// Processes with a file, folder, mapping or mount inside the folders,
/// whichever mount namespace they run in.
fn users(directories: &[&Path]) -> io::Result<Vec<User>> {
    let targets = directories
        .iter()
        .map(|directory| Target::of(directory))
        .collect::<io::Result<Vec<_>>>()?;
    let own = std::process::id();
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc")?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let base = entry.path();
        let mut paths: Vec<OsString> = ["cwd", "root", "exe"]
            .iter()
            .filter_map(|name| fs::read_link(base.join(name)).ok())
            .map(PathBuf::into_os_string)
            .collect();
        if let Ok(fds) = fs::read_dir(base.join("fd")) {
            paths.extend(
                fds.flatten()
                    .filter_map(|fd| fs::read_link(fd.path()).ok())
                    .map(PathBuf::into_os_string),
            );
        }
        if let Ok(maps) = fs::read(base.join("maps")) {
            for line in maps.split(|&byte| byte == b'\n') {
                if let Some(at) = line.iter().position(|&byte| byte == b'/') {
                    paths.push(OsString::from_vec(line[at..].to_vec()));
                }
            }
        }
        let mountinfo = fs::read(base.join("mountinfo")).unwrap_or_default();
        let busy = targets.iter().any(|target| {
            target.mounted_in(&mountinfo)
                || paths
                    .iter()
                    .any(|path| inside(path.as_bytes(), &target.path))
        });
        if busy {
            let command = fs::read_to_string(base.join("comm"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            found.push(User {
                pid,
                command,
                unit: unit(pid),
            });
        }
    }
    Ok(found)
}

fn systemctl(verb: &str, units: &[String]) -> io::Result<()> {
    if units.is_empty() {
        return Ok(());
    }
    let status = Command::new("systemctl").arg(verb).args(units).status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "systemctl {verb} {} failed",
            units.join(" ")
        )));
    }
    Ok(())
}

/// Units stopped for the move, masked until it ends so that nothing, such as
/// a crash recovery that restarts what it depends on, starts them again
/// while a folder is copied; unmasked and started again when dropped. The
/// mask is a runtime one, so a reboot clears it too.
struct Stopped {
    units: Vec<String>,
    masked: Vec<String>,
}

impl Drop for Stopped {
    fn drop(&mut self) {
        let unmasked = self.masked.is_empty()
            || Command::new("systemctl")
                .args(["unmask", "--runtime", "--quiet", "--"])
                .args(&self.masked)
                .status()
                .is_ok_and(|status| status.success());
        if unmasked {
            if let Err(error) = systemctl("start", &self.units) {
                eprintln!("phonewave-encryption: {error}; start them by hand");
            }
        } else {
            eprintln!(
                "phonewave-encryption: could not unmask {}; `systemctl unmask --runtime` them and start them by hand",
                self.masked.join(" ")
            );
        }
    }
}

/// Stops the services that use the folders, the one that opened a login
/// session with PAM included. Another login session or a process outside
/// any service is not stopped: the move refuses instead.
fn stop_users(directories: &[&Path]) -> io::Result<Stopped> {
    let found = users(directories)?;
    let mut units = BTreeSet::new();
    let mut refused = Vec::new();
    let mut sessions = HashMap::new();
    for user in &found {
        let unit = match &user.unit {
            Some(scope) if scope.starts_with("session-") && scope.ends_with(".scope") => sessions
                .entry(scope.clone())
                .or_insert_with(|| session_service(scope))
                .clone()
                .or_else(|| user.unit.clone()),
            other => other.clone(),
        };
        match &unit {
            Some(unit) if unit.ends_with(".service") => {
                units.insert(unit.clone());
            }
            other => refused.push(format!(
                "{} ({}) in {}",
                user.pid,
                user.command,
                other.as_deref().unwrap_or("no unit")
            )),
        }
    }
    if !refused.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!(
                "in use outside a service, close them first: {}",
                refused.join(", ")
            ),
        ));
    }
    let units: Vec<String> = units.into_iter().collect();
    if !units.is_empty() {
        println!("stopping {}", units.join(" "));
    }
    // A transient unit cannot be masked, and nothing restarts one either.
    let masked = units
        .iter()
        .filter(|unit| {
            Command::new("systemctl")
                .args(["mask", "--runtime", "--quiet", "--"])
                .arg(unit)
                .status()
                .is_ok_and(|status| status.success())
        })
        .cloned()
        .collect();
    let stopped = Stopped {
        units: units.clone(),
        masked,
    };
    systemctl("stop", &units)?;
    // A session's other processes leave once its leader has: give them time.
    let mut left = users(directories)?;
    for _ in 0..20 {
        if left.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        left = users(directories)?;
    }
    if !left.is_empty() {
        let names: Vec<String> = left
            .iter()
            .map(|user| format!("{} ({})", user.pid, user.command))
            .collect();
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("still in use: {}", names.join(", ")),
        ));
    }
    Ok(stopped)
}

fn disk_usage(directory: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(directory)?;
    let mut total = metadata.blocks() * 512;
    if metadata.is_dir() {
        for entry in fs::read_dir(directory)? {
            total += disk_usage(&entry?.path())?;
        }
    }
    Ok(total)
}

fn free_bytes(path: &Path) -> io::Result<u64> {
    let path = c_path(path)?;
    // SAFETY: statvfs is plain data, filled by the call.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and valid storage.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stats.f_bavail as u64 * stats.f_frsize as u64)
}

fn xattrs(path: &Path) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let name = c_path(path)?;
    let mut list = vec![0u8; 65536];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    let length = unsafe { libc::llistxattr(name.as_ptr(), list.as_mut_ptr().cast(), list.len()) };
    if length < 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOTSUP) {
            Ok(Vec::new())
        } else {
            Err(error)
        };
    }
    let mut found = Vec::new();
    for attribute in list[..length as usize]
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
    {
        let attribute_name = CString::new(attribute).expect("no NUL inside");
        let mut value = vec![0u8; 65536];
        // SAFETY: NUL-terminated names and a buffer of the length given.
        let size = unsafe {
            libc::lgetxattr(
                name.as_ptr(),
                attribute_name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if size < 0 {
            return Err(io::Error::last_os_error());
        }
        value.truncate(size as usize);
        found.push((attribute.to_vec(), value));
    }
    found.sort();
    Ok(found)
}

fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut left, mut right) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        // A short read is the end of the file.
        let count = read_full(&mut a, &mut left)?;
        if read_full(&mut b, &mut right)? != count || left[..count] != right[..count] {
            return Ok(false);
        }
        if count < left.len() {
            return Ok(true);
        }
    }
}

fn read_full(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// What a check covered.
#[derive(Default, Debug)]
pub struct Checked {
    pub entries: u64,
    pub bytes: u64,
}

fn mismatch(path: &Path, what: &str) -> io::Error {
    io::Error::other(format!("the copy differs at {}: {what}", path.display()))
}

/// Compares the copy `b` with the original `a`, entry by entry: type, mode,
/// owner, times, size, contents, link targets, devices, extended
/// attributes, and hard links.
pub fn compare(a: &Path, b: &Path) -> io::Result<Checked> {
    let mut checked = Checked::default();
    let mut links = HashMap::new();
    compare_entry(a, b, true, &mut links, &mut checked)?;
    Ok(checked)
}

fn compare_entry(
    a: &Path,
    b: &Path,
    top: bool,
    links: &mut HashMap<u64, u64>,
    checked: &mut Checked,
) -> io::Result<()> {
    let (left, right) = (fs::symlink_metadata(a)?, fs::symlink_metadata(b)?);
    checked.entries += 1;
    if left.mode() != right.mode() {
        return Err(mismatch(a, "type or mode"));
    }
    if left.uid() != right.uid() || left.gid() != right.gid() {
        return Err(mismatch(a, "owner"));
    }
    if !top
        && !left.is_dir()
        && (left.mtime() != right.mtime() || left.mtime_nsec() != right.mtime_nsec())
    {
        return Err(mismatch(a, "modification time"));
    }
    if xattrs(a)? != xattrs(b)? {
        return Err(mismatch(a, "extended attributes"));
    }
    let kind = left.file_type();
    if kind.is_file() {
        if left.nlink() > 1 {
            match links.get(&left.ino()) {
                Some(&copy) if copy != right.ino() => return Err(mismatch(a, "hard links")),
                Some(_) => return Ok(()),
                None => {
                    links.insert(left.ino(), right.ino());
                }
            }
        }
        if left.len() != right.len() || !same_contents(a, b)? {
            return Err(mismatch(a, "contents"));
        }
        checked.bytes += left.len();
    } else if kind.is_symlink() {
        if fs::read_link(a)? != fs::read_link(b)? {
            return Err(mismatch(a, "link target"));
        }
    } else if kind.is_dir() {
        let names = |path: &Path| -> io::Result<BTreeSet<OsString>> {
            fs::read_dir(path)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect()
        };
        let (left_names, right_names) = (names(a)?, names(b)?);
        if left_names != right_names {
            let missing: Vec<&OsStr> = left_names
                .symmetric_difference(&right_names)
                .map(OsString::as_os_str)
                .collect();
            return Err(mismatch(a, &format!("entries {missing:?}")));
        }
        for name in &left_names {
            compare_entry(&a.join(name), &b.join(name), false, links, checked)?;
        }
    } else if left.rdev() != right.rdev() {
        return Err(mismatch(a, "device"));
    }
    Ok(())
}

/// What `migrate` found or did.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    Already,
    Resumed,
    Done,
}

/// Moves the plain folders under the key, calling `report` for each. The
/// services that use any of them stop once, before the first copy, and start
/// again after the last, so none of them writes into a folder being copied.
pub fn migrate(
    directories: &[PathBuf],
    state: &State,
    mut report: impl FnMut(&Path, Moved),
) -> io::Result<()> {
    let mut pending = Vec::new();
    for directory in directories {
        let (directory, identifier) = checked(directory, state)?;
        match prepare(&directory, &identifier)? {
            Some(found) => report(&directory, found),
            None => pending.push((directory, identifier)),
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let folders: Vec<&Path> = pending.iter().map(|(folder, _)| folder.as_path()).collect();
    let stopped = stop_users(&folders)?;
    for (directory, identifier) in &pending {
        move_folder(directory, identifier)?;
        report(directory, Moved::Done);
    }
    drop(stopped);
    Ok(())
}

/// What an earlier run left of `directory`'s move: Some when there is
/// nothing to copy, None when the folder is plain and ready to move.
fn prepare(directory: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<Option<Moved>> {
    let identifier = *identifier;
    let (staging, plain) = (
        sibling(directory, ".encrypting"),
        sibling(directory, ".plain"),
    );
    match fscrypt::policy(directory)? {
        Some(found) if found == identifier => {
            if exists(&staging) && fscrypt::policy(&staging)?.is_none() {
                if exists(&plain) {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} exists", plain.display()),
                    ));
                }
                fs::rename(&staging, &plain)?;
                sync_parent(&plain)?;
                return Ok(Some(Moved::Resumed));
            }
            return Ok(Some(Moved::Already));
        }
        Some(_) => return Err(io::Error::other("encrypted under another key")),
        None => {}
    }
    if exists(&plain) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists: move it away first", plain.display()),
        ));
    }
    if exists(&staging) {
        // Only an earlier run's copy, under this key, is deleted.
        if fscrypt::policy(&staging)? != Some(identifier) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not an earlier copy", staging.display()),
            ));
        }
        println!("removing the copy an earlier run left");
        fs::remove_dir_all(&staging)?;
    }
    Ok(None)
}

/// Copies the plain folder `directory` into an encrypted one, checks the
/// copy and swaps the two, while nothing uses it.
fn move_folder(directory: &Path, identifier: &[u8; IDENTIFIER_SIZE]) -> io::Result<()> {
    let (staging, plain) = (
        sibling(directory, ".encrypting"),
        sibling(directory, ".plain"),
    );
    let needed = disk_usage(directory)? + SPARE_BYTES;
    let free = free_bytes(directory)?;
    if free < needed {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!(
                "{} MiB free, the copy needs {} MiB",
                free >> 20,
                needed >> 20
            ),
        ));
    }
    let original = fs::symlink_metadata(directory)?;
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    std::os::unix::fs::chown(&staging, Some(original.uid()), Some(original.gid()))?;
    fscrypt::set_policy(&staging, identifier)?;
    println!("copying {}", directory.display());
    let mut source = directory.as_os_str().to_owned();
    source.push("/.");
    let status = Command::new("cp")
        .args(["-a", "--"])
        .arg(&source)
        .arg(&staging)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("cp failed; the original is untouched"));
    }
    sync_filesystem(&staging)?;
    let checked = compare(directory, &staging)?;
    println!(
        "checked {} entries, {} MiB, every one the same",
        checked.entries,
        checked.bytes >> 20
    );
    exchange(&staging, directory)?;
    sync_parent(directory)?;
    fs::rename(&staging, &plain)?;
    sync_parent(&plain)?;
    Ok(())
}

/// Deletes the plain original of a moved folder, then trims the freed blocks.
pub fn finish(directory: &Path, state: &State) -> io::Result<()> {
    let (directory, identifier) = checked(directory, state)?;
    let plain = sibling(&directory, ".plain");
    if fscrypt::policy(&directory)? != Some(identifier) {
        return Err(io::Error::other("not moved yet"));
    }
    if !exists(&plain) {
        return Ok(());
    }
    if fscrypt::policy(&plain)?.is_some() {
        return Err(io::Error::other(format!(
            "{} is encrypted: not the original",
            plain.display()
        )));
    }
    if mounts_below(&plain)? {
        return Err(io::Error::other(format!(
            "something is mounted below {}",
            plain.display()
        )));
    }
    println!("deleting {}", plain.display());
    fs::remove_dir_all(&plain)?;
    sync_parent(&plain)?;
    let filesystem = mount_point(&directory)?;
    let _ = Command::new("fstrim").arg(&filesystem).status();
    Ok(())
}

/// Puts the plain original back and keeps the encrypted folder as
/// `D.encrypted`. Changes made since the move stay only there.
pub fn rollback(directory: &Path, state: &State) -> io::Result<()> {
    let (directory, identifier) = checked(directory, state)?;
    let (plain, encrypted) = (
        sibling(&directory, ".plain"),
        sibling(&directory, ".encrypted"),
    );
    if fscrypt::policy(&directory)? != Some(identifier)
        || !exists(&plain)
        || fscrypt::policy(&plain)?.is_some()
    {
        return Err(io::Error::other("nothing to roll back"));
    }
    if exists(&encrypted) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists", encrypted.display()),
        ));
    }
    let stopped = stop_users(&[&directory, &plain])?;
    exchange(&plain, &directory)?;
    sync_parent(&directory)?;
    fs::rename(&plain, &encrypted)?;
    sync_parent(&encrypted)?;
    drop(stopped);
    Ok(())
}

fn mounts_below(directory: &Path) -> io::Result<bool> {
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let directory = directory.as_os_str().as_bytes();
    Ok(mounts
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .any(|mount| inside(mount.as_bytes(), directory)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_matches_whole_components() {
        assert!(inside(b"/home/logix", b"/home/logix"));
        assert!(inside(b"/home/logix/a", b"/home/logix"));
        assert!(!inside(b"/home/logix2", b"/home/logix"));
        assert!(!inside(b"/home", b"/home/logix"));
    }

    #[test]
    fn compare_finds_a_changed_byte() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        fs::create_dir_all(a.join("x/y")).unwrap();
        fs::write(a.join("x/y/file"), vec![7u8; 3 << 20]).unwrap();
        std::os::unix::fs::symlink("y/file", a.join("x/link")).unwrap();
        fs::hard_link(a.join("x/y/file"), a.join("x/hard")).unwrap();
        let status = Command::new("cp")
            .arg("-a")
            .arg(&a)
            .arg(&b)
            .status()
            .unwrap();
        assert!(status.success());
        let checked = compare(&a, &b).unwrap();
        assert_eq!(checked.entries, 6);
        assert_eq!(checked.bytes, 3 << 20);

        let mut bytes = fs::read(b.join("x/y/file")).unwrap();
        bytes[2 << 20] = 8;
        let times = fs::metadata(a.join("x/y/file"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(b.join("x/y/file"), bytes).unwrap();
        File::options()
            .write(true)
            .open(b.join("x/y/file"))
            .unwrap()
            .set_modified(times)
            .unwrap();
        assert!(
            compare(&a, &b)
                .unwrap_err()
                .to_string()
                .contains("contents")
        );
    }

    #[test]
    fn compare_finds_a_missing_entry() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("one"), b"1").unwrap();
        Command::new("cp")
            .arg("-a")
            .arg(&a)
            .arg(&b)
            .status()
            .unwrap();
        fs::write(a.join("two"), b"2").unwrap();
        assert!(compare(&a, &b).unwrap_err().to_string().contains("entries"));
    }
}
