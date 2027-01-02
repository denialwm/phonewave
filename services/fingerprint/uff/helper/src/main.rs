// SPDX-License-Identifier: LGPL-2.1-or-later
//! fprintd's bridge to a phone's fingerprint sensor. Contact and trusted
//! operations are separate children. The phone's boot image tail says which:
//! its fingerprint/sensor.conf names the worker that speaks the sensor's
//! signed app, the app, and the contact child, which asks Denial to light an
//! optical sensor or watches the touchscreen for one that needs no light.
use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
    time::{Duration, Instant},
};

/// fprintd's drop-in binds the running kernel's boot image tail here.
const TAIL: &str = "/run/phonewave-fingerprint/tail";
const PROGRAMS: &str = "/usr/lib/phonewave-fingerprint";
/// One bridge at a time. In the root-only directory fprintd's drop-in
/// leaves writable: its sandbox mounts the rest of /run read-only.
const LOCK: &str = "/run/phonewave-fingerprint/bridge.lock";
/// Where the sensor sits on the panel, as Denial reads it.
const PROFILE: &str = "/etc/denial/fingerprint.json";
/// A verification without a match leaves a warm worker warm; the next
/// attempt's bridge connects here (root-only directory).
const WARM_SOCKET: &str = "/run/phonewave-fingerprint/verify.sock";

static STOP: AtomicBool = AtomicBool::new(false);
static STOP_WAKE_RD: AtomicI32 = AtomicI32::new(-1);
static STOP_WAKE_WR: AtomicI32 = AtomicI32::new(-1);
extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
    let fd = STOP_WAKE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let b: u8 = 1;
        unsafe { libc::write(fd, (&b as *const u8).cast(), 1) };
    }
}
type Result<T> = std::result::Result<T, String>;
fn fail<T>(message: &str) -> Result<T> {
    Err(message.into())
}
fn require(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        fail(message)
    }
}
fn emit(line: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "UFF1 {line}")
        .and_then(|_| out.flush())
        .map_err(|_| "output closed".into())
}
fn protected(path: &Path, limit: u64) -> Result<Vec<u8>> {
    require(path.is_absolute(), "absolute artifact path required")?;
    for ancestor in path.ancestors().skip(1) {
        let m = fs::symlink_metadata(ancestor).map_err(|_| "artifact parent unavailable")?;
        require(
            m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0,
            "unprotected artifact directory",
        )?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "artifact unavailable")?;
    let m = file
        .metadata()
        .map_err(|_| "artifact metadata unavailable")?;
    require(
        m.is_file()
            && m.uid() == 0
            && m.nlink() == 1
            && m.mode() & 0o022 == 0
            && m.len() > 0
            && m.len() <= limit,
        "unprotected artifact",
    )?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "artifact read failed")?;
    require(
        bytes.len() as u64 == m.len(),
        "artifact changed while reading",
    )?;
    Ok(bytes)
}
#[derive(Clone)]
struct Config {
    worker: PathBuf,
    firmware: Option<PathBuf>,
    /// None when Contact=sensor: the native worker owns finger detection and
    /// sleep transitions directly (capacitive sensors without a display area).
    contact: Option<PathBuf>,
    /// Denial's profile and the lighting device, for an optical sensor.
    presentation: Option<(String, String)>,
    /// The worker keeps the sensor up asleep in standby and rests after a
    /// miss for the next attempt.
    warm: bool,
    templates: u32,
    /// The phone's project name for the trusted app (Project=), passed to
    /// the worker as --project=.
    project: Option<String>,
    /// The sensor's circle for the contact children.
    area: String,
}
/// The groups of a key file: `[Group]` then `Key=value` lines.
fn key_file(text: &str) -> Result<HashMap<String, HashMap<String, String>>> {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut group = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = Some(name.to_string());
            groups.entry(name.into()).or_default();
            continue;
        }
        let (key, value) = line.split_once('=').ok_or("invalid sensor description")?;
        let group = group.as_ref().ok_or("sensor key outside a group")?;
        groups
            .get_mut(group)
            .unwrap()
            .insert(key.trim().into(), value.trim().into());
    }
    Ok(groups)
}
fn name_ok(name: &str, max: usize, extra: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= max
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
}
fn configuration() -> Result<Config> {
    require(unsafe { libc::geteuid() } == 0, "root required")?;
    let tail = Path::new(TAIL);
    let text = protected(&tail.join("fingerprint/sensor.conf"), 8192)?;
    let groups = key_file(std::str::from_utf8(&text).map_err(|_| "invalid sensor description")?)?;
    let sensor = groups.get("Sensor").ok_or("missing [Sensor]")?;
    let get = |key: &str| -> Result<&str> {
        sensor
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("missing sensor {key}"))
    };
    let program = |name: &str| -> Result<PathBuf> {
        require(name_ok(name, 32, b"-"), "invalid program name")?;
        let path = Path::new(PROGRAMS).join(name);
        protected(&path, 32 * 1024 * 1024)?;
        Ok(path)
    };
    let firmware = if let Some(rel) = sensor.get("Firmware").map(String::as_str) {
        let relative = Path::new(rel);
        require(
            !rel.is_empty()
                && relative.is_relative()
                && relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
            "firmware outside the tail",
        )?;
        let path = tail.join(relative);
        protected(&path, 32 * 1024 * 1024)?;
        Some(path)
    } else {
        None
    };
    let contact_name = get("Contact")?;
    let (contact, presentation, area) = if contact_name == "sensor" {
        (None, None, String::new())
    } else {
        let presentation = if contact_name == "presentation" {
            let profile = get("Presentation")?;
            let lighting = get("Illumination")?;
            require(
                name_ok(profile, 64, b"-")
                    && lighting
                        .strip_prefix("/dev/")
                        .is_some_and(|n| name_ok(n, 64, b"_")),
                "invalid presentation",
            )?;
            Some((profile.to_string(), lighting.to_string()))
        } else {
            None
        };
        (
            Some(program(contact_name)?),
            presentation,
            contact_area(Path::new(PROFILE))?,
        )
    };
    let project = sensor.get("Project").cloned();
    require(
        project.as_ref().is_none_or(|p| {
            !p.is_empty()
                && p.len() <= 31
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        }),
        "invalid sensor Project",
    )?;
    let templates = number(get("Templates")?)?;
    require((1..=20).contains(&templates), "invalid sensor Templates")?;
    Ok(Config {
        worker: program(&format!("{}-worker", get("Worker")?))?,
        firmware,
        contact,
        presentation,
        warm: matches!(sensor.get("Warm").map(String::as_str), Some("true")),
        templates,
        project,
        area,
    })
}
/// The sensor's circle on the panel, from Denial's profile, as the contact
/// children read it: "panel_width panel_height left top size".
fn contact_area(profile: &Path) -> Result<String> {
    let v: Value =
        serde_json::from_slice(&protected(profile, 8192)?).map_err(|_| "invalid sensor profile")?;
    let field = |key: &str| v[key].as_u64().ok_or("invalid sensor area");
    let size = field("width")?;
    require(field("height")? == size, "sensor area is not square")?;
    Ok(format!(
        "{} {} {} {} {size}",
        field("panel_width")?,
        field("panel_height")?,
        field("x")?,
        field("y")?
    ))
}
/// A property of seat0 or of one of its sessions, as logind reports it.
fn logind(args: &[&str]) -> Result<String> {
    let out = Command::new("loginctl")
        .args(args)
        .arg("--value")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "Denial session unavailable")?;
    require(out.status.success(), "Denial session unavailable")?;
    let text = String::from_utf8(out.stdout).map_err(|_| "Denial session unavailable")?;
    Ok(text.trim().to_string())
}
/// The processes right below PID, from every one of its threads.
fn children(pid: i32) -> Vec<i32> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(|t| t.ok())
        .filter_map(|t| fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|c| {
            c.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<i32>>()
        })
        .collect()
}
/// The processes below ROOT, ROOT included, that are the target, without
/// looking below a target: a compositor nested in Denial is not another one.
fn shallowest(
    root: i32,
    target: impl Fn(i32) -> bool,
    children: impl Fn(i32) -> Vec<i32>,
) -> Vec<i32> {
    let (mut found, mut queue, mut seen) = (Vec::new(), vec![root], 0);
    while let Some(pid) = queue.pop() {
        seen += 1;
        if seen > 4096 {
            break;
        }
        if target(pid) {
            found.push(pid);
        } else {
            queue.extend(children(pid));
        }
    }
    found
}
/// The Denial on the screen, its runtime folder and its one Wayland socket.
/// The screen is seat0's active session, whether denial.service or a greeter
/// started it; Denial is the one deniald below the session's leader (the
/// service's or the greeter's process, then a session script). It runs as
/// whoever owns it: setup's account until setup restarts it as the account
/// it made. The presentation client pins its peer to exactly this process.
fn compositor() -> Result<(i32, u32, String, String)> {
    let session = logind(&["show-seat", "seat0", "--property=ActiveSession"])?;
    require(
        !session.is_empty() && session.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Denial session unavailable",
    )?;
    let leader: i32 = logind(&["show-session", &session, "--property=Leader"])?
        .parse()
        .map_err(|_| "Denial session unavailable")?;
    require(leader > 0, "Denial session unavailable")?;
    let deniald = Path::new("/usr/bin/deniald");
    let denial = shallowest(
        leader,
        |pid| fs::read_link(format!("/proc/{pid}/exe")).ok().as_deref() == Some(deniald),
        children,
    );
    require(denial.len() == 1, "Denial process unavailable")?;
    let pid = denial[0];
    let uid = fs::metadata(format!("/proc/{pid}"))
        .map_err(|_| "Denial process unavailable")?
        .uid();
    require(uid > 0, "Denial runs as root")?;
    let runtime = format!("/run/user/{uid}");
    // The listener is created after exec, so the process environment need
    // not name WAYLAND_DISPLAY: take the one live socket the user owns.
    let sockets: Vec<String> = fs::read_dir(&runtime)
        .map_err(|_| "compositor runtime unavailable")?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let digits = name.strip_prefix("wayland-")?;
            let m = fs::symlink_metadata(e.path()).ok()?;
            use std::os::unix::fs::FileTypeExt;
            (!digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && m.file_type().is_socket()
                && m.uid() == uid)
                .then_some(name)
        })
        .collect();
    require(sockets.len() == 1, "ambiguous compositor socket")?;
    Ok((pid, uid, runtime, sockets[0].clone()))
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CState {
    Starting,
    Waiting,
    Down,
    Presenting,
    Ready,
    Finishing,
}
struct Contact {
    state: CState,
    stopped: bool,
    /* Released once the image is taken: a lift after that ends the
     * contact as cleanly as a finish does. */
    released: bool,
    lifted: bool,
    /* The sensor is reading the finger and needs nothing more from the
     * contact: a lift now leaves the answer to the sensor. */
    reading: bool,
    /* Before capture begins during enrollment, an early lift retries the
     * touch instead of ending the whole enrollment session. */
    early_retry: bool,
    suspended: bool,
    pending: Option<bool>,
}
impl Contact {
    fn new() -> Self {
        Self {
            state: CState::Starting,
            stopped: false,
            released: false,
            lifted: false,
            reading: false,
            early_retry: false,
            suspended: false,
            pending: None,
        }
    }
    fn record(&mut self, line: &str) -> Result<()> {
        match line {
            "DFP1 waiting" if self.state == CState::Starting => self.state = CState::Waiting,
            "DFP1 down 1" if self.state == CState::Waiting && !self.suspended => {
                self.state = CState::Down
            }
            // Lifted before the worker could use the finger, such as while
            // it still loads: the child waits for the next one.
            "DFP1 up 1" if self.state == CState::Down => self.state = CState::Waiting,
            "DFP1 ready 1" if self.state == CState::Presenting => self.state = CState::Ready,
            "DFP1 stopped 1 0" if self.state == CState::Finishing && !self.stopped => {
                self.stopped = true
            }
            line if self.early_retry
                && self.state == CState::Finishing
                && self.lifted
                && !self.released
                && !self.stopped
                && line.starts_with("DFP1 stopped 1 ")
                && number(&line["DFP1 stopped 1 ".len()..]).is_ok() =>
            {
                self.stopped = true
            }
            "DFP1 lost 1" if self.state == CState::Finishing && self.released && !self.stopped => {
                self.stopped = true;
                self.lifted = true;
            }
            "DFP1 lost 1" if self.state == CState::Ready && self.reading => {
                self.state = CState::Finishing;
                self.stopped = true;
                self.lifted = true;
            }
            "DFP1 lost 1"
                if self.early_retry
                    && !self.released
                    && !self.lifted
                    && matches!(self.state, CState::Down | CState::Presenting | CState::Ready) =>
            {
                self.state = CState::Finishing;
                self.lifted = true;
            }
            "DFP1 suspended" if self.pending == Some(true) && self.state == CState::Waiting => {
                self.pending = None;
                self.suspended = true;
                emit("suspended")?;
            }
            "DFP1 resumed" if self.pending == Some(false) && self.state == CState::Waiting => {
                self.pending = None;
                self.suspended = false;
                emit("resumed")?;
            }
            "DFP1 suspend-busy" if self.pending == Some(true) => {
                self.pending = None;
                emit("suspend-busy")?;
            }
            _ => return fail("contact cancelled or invalid transition"),
        }
        Ok(())
    }
    fn complete(&self, success: bool) -> Result<()> {
        require(
            self.state == CState::Finishing
                && (self.stopped || (self.early_retry && self.lifted && !self.released))
                && (success || self.lifted),
            "contact cleanup unconfirmed",
        )
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NState {
    Starting,
    Standby,
    Activating,
    Prepared,
    Capturing,
    Sample,
    Finishing,
    Resting,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sample {
    code: u32,
    remaining: u32,
    id: u32,
    total: u32,
}
struct Native {
    operation: String,
    state: NState,
    /* The worker has the image; the finger is no longer needed. */
    captured: bool,
    /* Told to rest rather than finish: it stays up for the next attempt. */
    rest: bool,
    cleaned: bool,
    /* Sleep state when Contact=sensor delegates finger detection to the worker. */
    sensor_contact: bool,
    suspended: bool,
    pending: Option<bool>,
    sample: Option<Sample>,
    result: Option<(u32, u32)>,
    ids: Vec<u32>,
    templates: u32,
}
impl Native {
    fn new(operation: &str, templates: u32, sensor_contact: bool) -> Self {
        Self {
            templates,
            operation: operation.into(),
            state: NState::Starting,
            captured: false,
            rest: false,
            cleaned: false,
            sensor_contact,
            suspended: false,
            pending: None,
            sample: None,
            result: None,
            ids: Vec::new(),
        }
    }
    fn record(&mut self, line: &str) -> Result<()> {
        require(self.result.is_none(), "record after native result")?;
        let parts: Vec<&str> = line.split(' ').collect();
        match parts.as_slice() {
            ["UFW1", "standby"] if self.state == NState::Starting && self.operation == "verify" => {
                self.state = NState::Standby
            }
            ["UFW1", "down"]
                if self.sensor_contact
                    && self.operation == "verify"
                    && self.state == NState::Standby
                    && !self.suspended =>
            {
                self.state = NState::Prepared
            }
            ["UFW1", "suspended"]
                if self.sensor_contact
                    && self.pending == Some(true)
                    && self.state == NState::Standby =>
            {
                self.pending = None;
                self.suspended = true;
                emit("suspended")?;
            }
            ["UFW1", "resumed"]
                if self.sensor_contact
                    && self.pending == Some(false)
                    && self.state == NState::Standby =>
            {
                self.pending = None;
                self.suspended = false;
                emit("resumed")?;
            }
            ["UFW1", "suspend-busy"] if self.sensor_contact && self.pending == Some(true) => {
                self.pending = None;
                emit("suspend-busy")?;
            }
            ["UFW1", "prepared"]
                if (self.operation == "enroll" && self.state == NState::Starting)
                    || (self.operation == "verify" && self.state == NState::Activating) =>
            {
                self.state = NState::Prepared
            }
            ["UFW1", "captured"] if self.state == NState::Capturing && !self.captured => {
                self.captured = true
            }
            ["UFW1", "sample", code, remaining, id, total] if self.state == NState::Capturing => {
                let s = Sample {
                    code: number(code)?,
                    remaining: number(remaining)?,
                    id: number(id)?,
                    total: number(total)?,
                };
                require(
                    matches!(s.code, 0 | 1 | 3) && s.remaining <= 100 && s.total <= 101,
                    "invalid sample",
                )?;
                if self.operation == "verify" {
                    require(
                        (s.code == 0 && s.id != 0) || (s.code != 0 && s.id == 0),
                        "invalid verification identifier",
                    )?;
                } else {
                    require(
                        s.code != 1 && (s.code != 0 || s.total > 0),
                        "invalid enrollment sample",
                    )?;
                }
                self.sample = Some(s);
                self.state = NState::Sample;
            }
            ["UFW1", "resting"] if self.state == NState::Finishing && self.rest => {
                self.state = NState::Resting
            }
            ["UFW1", "idle"] if self.state == NState::Finishing && self.operation == "enroll" => {
                let s = self.sample.ok_or("missing sample")?;
                require(s.code != 0 || s.remaining != 0, "idle after final sample")?;
                self.state = NState::Prepared;
            }
            ["UFW1", "cleaned"]
                if !self.cleaned && matches!(self.operation.as_str(), "enroll" | "verify") =>
            {
                self.cleaned = true
            }
            ["UFF1", "item", id] if self.operation == "list" => {
                let id = number(id)?;
                require(
                    id != 0 && !self.ids.contains(&id) && (self.ids.len() as u32) < self.templates,
                    "invalid template identifier",
                )?;
                self.ids.push(id);
            }
            ["UFF1", "result", code, id] => {
                let code = number(code)?;
                let id = number(id)?;
                require(matches!(code, 0 | 1 | 3), "invalid result")?;
                if matches!(self.operation.as_str(), "verify" | "enroll") {
                    let s = self.sample.ok_or("missing sample")?;
                    require(
                        self.cleaned && self.state == NState::Finishing,
                        "result before confirmed cleanup",
                    )?;
                    // A sensor that names a new print only when it stores it,
                    // after the finish, reports the final sample with id 0.
                    require(
                        code == s.code && (id == s.id || (self.operation == "enroll" && s.id == 0)),
                        "result differs from its sample",
                    )?;
                    if self.operation == "enroll" {
                        require(
                            code == 0 && id != 0 && s.remaining == 0,
                            "incomplete enrollment",
                        )?;
                    }
                } else {
                    require(code == 0 && id == 0, "unexpected passive result")?;
                }
                self.result = Some((code, id));
            }
            _ => return fail("invalid native record or transition"),
        }
        Ok(())
    }
    fn complete(&self, success: bool) -> Result<(u32, u32)> {
        require(
            success && self.result.is_some(),
            "native cleanup or operation failed",
        )?;
        Ok(self.result.unwrap())
    }
}
fn number(s: &str) -> Result<u32> {
    require(
        !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()),
        "invalid integer",
    )?;
    s.parse().map_err(|_| "integer out of range".into())
}
struct Process {
    /// None for a warm worker adopted from an earlier bridge.
    child: Option<Child>,
    /// Readable once the process has exited; for an adopted worker only
    /// the last resort to end it.
    pidfd: Option<OwnedFd>,
    input: File,
    output: File,
    buffer: Vec<u8>,
    bytes: usize,
    eof: bool,
    status: Option<bool>,
}
fn pidfd(pid: i32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}
fn readable(fd: i32, ms: i32) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    (unsafe { libc::poll(&mut p, 1, ms) }) == 1
}
/// The warm worker, if one is listening: root, as its directory demands.
fn connect_warm(path: &Path) -> Option<(UnixStream, i32)> {
    let stream = UnixStream::connect(path).ok()?;
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut size,
        )
    } == 0
        && size as usize == std::mem::size_of::<libc::ucred>()
        && peer.uid == unsafe { libc::geteuid() };
    ok.then_some((stream, peer.pid))
}
impl Process {
    fn spawn(mut cmd: Command) -> Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn().map_err(|_| "child start failed")?;
        let input = child.stdin.take().ok_or("missing child input")?;
        let output = child.stdout.take().ok_or("missing child output")?;
        Ok(Self {
            pidfd: pidfd(child.id() as i32),
            child: Some(child),
            input: File::from(OwnedFd::from(input)),
            output: File::from(OwnedFd::from(output)),
            buffer: Vec::new(),
            bytes: 0,
            eof: false,
            status: None,
        })
    }
    fn adopt((stream, pid): (UnixStream, i32)) -> Result<Self> {
        let input = stream.try_clone().map_err(|_| "warm worker unavailable")?;
        Ok(Self {
            child: None,
            pidfd: Some(pidfd(pid).ok_or("warm worker unavailable")?),
            input: File::from(OwnedFd::from(input)),
            output: File::from(OwnedFd::from(stream)),
            buffer: Vec::new(),
            bytes: 0,
            eof: false,
            status: None,
        })
    }
    fn exit_fd(&self) -> i32 {
        match (&self.child, &self.pidfd, self.status) {
            (Some(_), Some(fd), None) => fd.as_raw_fd(),
            _ => -1,
        }
    }
    fn send(&mut self, line: &str) -> Result<()> {
        writeln!(self.input, "{line}")
            .and_then(|_| self.input.flush())
            .map_err(|_| "child control closed".into())
    }
    fn poll_exit(&mut self) -> Result<()> {
        if self.status.is_none() {
            match self.child.as_mut() {
                Some(child) => {
                    if let Some(s) = child.try_wait().map_err(|_| "child wait failed")? {
                        self.status = Some(s.success());
                    }
                }
                // Not our child: it holds its stream until it exits, and
                // its records alone say how it ended.
                None => {
                    if self.eof {
                        self.status = Some(true);
                    }
                }
            }
        }
        Ok(())
    }
    fn joined(&mut self) -> Result<bool> {
        self.poll_exit()?;
        Ok(self.eof && self.status.is_some())
    }
    fn stop(&mut self) -> Result<()> {
        self.poll_exit()?;
        if self.status.is_some() {
            return Ok(());
        }
        match &self.child {
            Some(child) => unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            },
            // An adopted worker cancels at the end of its control stream.
            None => unsafe {
                libc::shutdown(self.input.as_raw_fd(), libc::SHUT_WR);
            },
        }
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            self.poll_exit()?;
            if self.status.is_some() {
                return Ok(());
            }
            if Instant::now() >= end {
                match self.child.as_mut() {
                    Some(child) => {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    None => unsafe {
                        libc::syscall(
                            libc::SYS_pidfd_send_signal,
                            self.pidfd.as_ref().unwrap().as_raw_fd(),
                            libc::SIGKILL,
                            std::ptr::null::<libc::siginfo_t>(),
                            0,
                        );
                    },
                }
                return fail("forced child termination; cleanup unconfirmed");
            }
            if self.child.is_some() {
                readable(self.pidfd.as_ref().map_or(-1, |fd| fd.as_raw_fd()), 20);
            } else if readable(self.output.as_raw_fd(), 20) {
                let mut b = [0u8; 1024];
                self.eof = !matches!(self.output.read(&mut b), Ok(n) if n > 0);
            }
        }
    }
}
struct Bridge {
    config: Config,
    retry_early_lift: bool,
    operation: String,
    argument: Option<String>,
    native: Option<Process>,
    contact: Option<Process>,
    n: Native,
    c: Contact,
    control: Vec<u8>,
    control_fd: i32,
    touch_at: Option<Instant>,
    warm: PathBuf,
}
impl Bridge {
    fn new(config: Config, operation: &str, argument: Option<String>) -> Self {
        let sensor_contact = config.contact.is_none();
        Self {
            retry_early_lift: config
                .presentation
                .as_ref()
                .is_some_and(|(profile, _)| profile == "goodix-g7"),
            n: Native::new(operation, config.templates, sensor_contact),
            config,
            operation: operation.into(),
            argument,
            native: None,
            contact: None,
            c: Contact::new(),
            control: Vec::new(),
            control_fd: 0,
            touch_at: None,
            warm: PathBuf::from(WARM_SOCKET),
        }
    }
    fn start_native(&mut self) -> Result<()> {
        // A verification takes over a warm worker; enrollment, listing and
        // deletion need the sensor to themselves, so they stop one first.
        // Probe and open only look, and accept a warm worker's power.
        match self.operation.as_str() {
            _ if !self.config.warm => {}
            "verify" => {
                if let Some(warm) = connect_warm(&self.warm) {
                    self.native = Some(Process::adopt(warm)?);
                    return Ok(());
                }
            }
            "probe" | "open" => {}
            _ => {
                if let Some(warm) = connect_warm(&self.warm) {
                    Process::adopt(warm)?.stop()?;
                }
            }
        }
        let mut c = Command::new(&self.config.worker);
        if let Some(project) = &self.config.project {
            c.arg(format!("--project={project}"));
        }
        c.arg(&self.operation);
        match &self.config.firmware {
            Some(fw) => {
                c.arg(fw);
            }
            None => {
                c.arg("-");
            }
        }
        c.env("UFF_CONTACT_AREA", &self.config.area);
        if let Some((profile, _)) = &self.config.presentation {
            c.env("UFF_PRESENTATION", profile);
        }
        if let Some(a) = &self.argument {
            c.arg(a);
        }
        self.native = Some(Process::spawn(c)?);
        Ok(())
    }
    fn start_contact(&mut self) -> Result<()> {
        let Some(contact_bin) = &self.config.contact else {
            return Ok(());
        };
        let mut c = Command::new(contact_bin);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg(&self.config.area);
        if let Some((profile, lighting)) = &self.config.presentation {
            let (pid, uid, runtime, display) = compositor()?;
            c.env("XDG_RUNTIME_DIR", runtime)
                .env("WAYLAND_DISPLAY", display)
                .args([profile, lighting])
                .arg(pid.to_string())
                .arg(uid.to_string());
        }
        self.contact = Some(Process::spawn(c)?);
        self.c = Contact::new();
        Ok(())
    }
    fn control(&mut self, line: &str) -> Result<()> {
        require(
            line == "suspend" || line == "resume",
            "invalid service control request",
        )?;
        if self.config.contact.is_none() {
            let p = self.native.as_mut();
            if self.operation != "verify"
                || self.n.state != NState::Standby
                || p.is_none()
                || p.as_ref().unwrap().eof
            {
                require(line == "suspend", "resume while capture active")?;
                return emit("suspend-busy");
            }
            require(
                self.n.pending.is_none() && (line == "resume") == self.n.suspended,
                "invalid sleep transition",
            )?;
            self.n.pending = Some(line == "suspend");
            return p.unwrap().send(line);
        }
        let p = self.contact.as_mut();
        if self.operation != "verify"
            || self.n.state != NState::Standby
            || p.is_none()
            || p.as_ref().unwrap().eof
            || self.c.state != CState::Waiting
        {
            require(line == "suspend", "resume while capture active")?;
            return emit("suspend-busy");
        }
        require(
            self.c.pending.is_none() && (line == "resume") == self.c.suspended,
            "invalid sleep transition",
        )?;
        self.c.pending = Some(line == "suspend");
        p.unwrap().send(line)
    }
    fn pump(&mut self, timeout: Duration) -> Result<()> {
        require(!STOP.load(Ordering::Relaxed), "cancelled")?;
        let mut fds = [
            libc::pollfd {
                fd: self
                    .contact
                    .as_ref()
                    .filter(|p| !p.eof)
                    .map_or(-1, |p| p.output.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.control_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self
                    .native
                    .as_ref()
                    .filter(|p| !p.eof)
                    .map_or(-1, |p| p.output.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            // A child's exit wakes the poll too, so its join is seen at once.
            libc::pollfd {
                fd: self.contact.as_ref().map_or(-1, Process::exit_fd),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.native.as_ref().map_or(-1, Process::exit_fd),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: STOP_WAKE_RD.load(Ordering::Relaxed),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return fail("poll failed");
        }
        // Contact is processed first: simultaneous finger-up invalidates a sample.
        for (index, fd) in fds.iter().enumerate() {
            if index > 2 || fd.fd < 0 || fd.revents == 0 {
                continue;
            }
            let mut b = [0u8; 1024];
            let n = unsafe { libc::read(fd.fd, b.as_mut_ptr().cast(), b.len()) };
            if n < 0 {
                return fail("child read failed");
            }
            let b = &b[..n as usize];
            if index == 1 {
                require(!b.is_empty(), "service control disconnected")?;
                self.control.extend_from_slice(b);
                require(self.control.len() <= 128, "oversized control")?;
                while let Some(pos) = self.control.iter().position(|v| *v == b'\n') {
                    let bytes: Vec<_> = self.control.drain(..=pos).collect();
                    let line = std::str::from_utf8(&bytes[..pos]).map_err(|_| "invalid control")?;
                    self.control(line)?;
                }
                continue;
            }
            let proc = if index == 0 {
                self.contact.as_mut().unwrap()
            } else {
                self.native.as_mut().unwrap()
            };
            proc.bytes += b.len();
            require(proc.bytes <= 16384, "excessive child output")?;
            if b.is_empty() {
                proc.eof = true;
                require(proc.buffer.is_empty(), "truncated child record")?;
                continue;
            }
            proc.buffer.extend_from_slice(b);
            require(proc.buffer.len() <= 2048, "oversized child record")?;
            while let Some(pos) = proc.buffer.iter().position(|v| *v == b'\n') {
                require(pos <= 80, "oversized protocol line")?;
                let bytes: Vec<_> = proc.buffer.drain(..=pos).collect();
                let line =
                    std::str::from_utf8(&bytes[..pos]).map_err(|_| "invalid child record")?;
                if index == 0 {
                    self.c.record(line)?;
                } else {
                    self.n.record(line)?;
                }
            }
        }
        require(!STOP.load(Ordering::Relaxed), "cancelled")?;
        if let Some(p) = self.contact.as_mut() {
            if p.joined()? {
                self.c.complete(p.status.unwrap())?;
            }
        }
        if let Some(p) = self.native.as_mut() {
            if p.joined()? {
                self.n.complete(p.status.unwrap())?;
            }
        }
        Ok(())
    }
    fn wait(&mut self, secs: u64, predicate: impl Fn(&Self) -> bool) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(secs);
        while !predicate(self) {
            let now = Instant::now();
            require(now < end, "operation timeout")?;
            self.pump(end - now)?;
        }
        Ok(())
    }
    fn joined_native(&self) -> bool {
        self.native
            .as_ref()
            .is_some_and(|p| p.eof && p.status.is_some())
    }
    fn joined_contact(&self) -> bool {
        self.contact
            .as_ref()
            .is_some_and(|p| p.eof && p.status.is_some())
    }
    fn run(&mut self) -> Result<()> {
        let op_start = Instant::now();
        self.start_native()?;
        if !matches!(self.operation.as_str(), "enroll" | "verify") {
            self.wait(30, |s| s.joined_native())?;
            let (code, id) = self
                .n
                .complete(self.native.as_ref().unwrap().status.unwrap())?;
            for id in &self.n.ids {
                emit(&format!("item {id}"))?;
            }
            return emit(&format!("result {code} {id}"));
        }
        if self.operation == "enroll" {
            self.wait(20, |s| s.n.state == NState::Prepared)?;
        }
        let sensor_contact = self.config.contact.is_none();
        let mut stages = 0u32;
        for _ in 0..100 {
            self.start_contact()?;
            if self.operation == "verify" {
                self.wait(20, |s| {
                    s.n.state == NState::Standby
                        || (sensor_contact && s.n.state == NState::Prepared)
                })?;
                // A warm worker keeps the sensor initialized and asleep
                // until the touch; another waits with it off.
                emit(if self.config.warm {
                    "power 2"
                } else {
                    "power 0"
                })?;
            }
            let (touch, ready) = if sensor_contact {
                if self.operation == "verify" {
                    self.wait(86400, |s| s.n.state == NState::Prepared)?;
                    let now = Instant::now();
                    self.touch_at = Some(now);
                    emit("power 1")?;
                    (now, now)
                } else {
                    let now = Instant::now();
                    self.touch_at = Some(now);
                    (now, now)
                }
            } else {
                self.c.early_retry = self.retry_early_lift && self.operation == "enroll";
                self.wait(
                    if self.operation == "enroll" {
                        120
                    } else {
                        86400
                    },
                    |s| s.c.state == CState::Down || (s.c.early_retry && s.c.lifted),
                )?;
                if self.c.lifted {
                    if let Some(p) = self.contact.as_mut() {
                        p.stop()?;
                    }
                    emit("retry")?;
                    continue;
                }
                let touch = Instant::now();
                self.touch_at = Some(touch);
                if self.operation == "verify" {
                    emit("power 1")?;
                    self.n.state = NState::Activating;
                    self.native.as_mut().unwrap().send("activate")?;
                }
                self.c.state = CState::Presenting;
                self.contact.as_mut().unwrap().send("present")?;
                self.wait(15, |s| {
                    (s.c.state == CState::Ready && s.n.state == NState::Prepared)
                        || (s.c.early_retry && s.c.lifted)
                })?;
                if self.c.lifted {
                    self.wait(5, |s| s.joined_contact())?;
                    self.touch_at = None;
                    emit("retry")?;
                    continue;
                }
                (touch, Instant::now())
            };
            self.n.state = NState::Capturing;
            self.n.captured = false;
            // An optical sensor's light goes with the finger; a sensor that
            // needs none may have read it before the lift.
            self.c.reading = self.operation == "verify" && self.config.presentation.is_none();
            self.native.as_mut().unwrap().send("capture")?;
            let capture_timeout = if sensor_contact && self.operation == "enroll" {
                120
            } else {
                25
            };
            self.wait(capture_timeout, |s| {
                s.n.captured || s.n.state == NState::Sample
            })?;
            let captured = Instant::now();
            // The finger may lift once the image is taken; the comparison
            // goes on without it.
            if !sensor_contact && self.n.captured && self.c.state != CState::Finishing {
                self.release_contact()?;
            }
            self.wait(25, |s| s.n.state == NState::Sample)?;
            let sample_at = Instant::now();
            let sample = self.n.sample.unwrap();
            // Lifted during the reading: a match stands, anything else is
            // no wrong finger, only a short touch.
            require(
                sample.code == 0
                    || !self.c.lifted
                    || self.c.released
                    || self.c.early_retry,
                "contact lost before the image",
            )?;
            if !sensor_contact && self.c.state != CState::Finishing {
                self.release_contact()?;
            }
            let verify = self.operation == "verify";
            // A verification's answer is the sample's: report it now, and
            // clean up the contact and the secure session after it, together.
            if verify {
                emit(&format!("result {} {}", sample.code, sample.id))?;
            }
            let reported = Instant::now();
            // Without a match the next attempt follows: the worker rests
            // with the sensor up instead of shutting down.
            let rest = verify && sample.code != 0 && self.config.warm;
            // An enrollment commits its template at the finish: the contact
            // must have withdrawn first, Denial's overlay included.
            if !sensor_contact && !verify {
                self.wait(5, |s| s.joined_contact())?;
            }
            self.n.state = NState::Finishing;
            self.n.rest = rest;
            self.native
                .as_mut()
                .unwrap()
                .send(if rest { "rest" } else { "finish" })?;
            if !sensor_contact {
                self.wait(5, |s| s.joined_contact())?;
                self.c
                    .complete(self.contact.as_ref().unwrap().status.unwrap())?;
            }
            let final_sample = verify || (sample.code == 0 && sample.remaining == 0);
            if final_sample {
                let mut result = None;
                if rest {
                    self.wait(5, |s| s.n.state == NState::Resting)?;
                    // It outlives this bridge.
                    self.native = None;
                } else {
                    self.wait(20, |s| s.joined_native())?;
                    result = Some(
                        self.n
                            .complete(self.native.as_ref().unwrap().status.unwrap())?,
                    );
                }
                let done = Instant::now();
                eprintln!("fingerprint timing phase_ms start_to_touch={} touch_to_ready={} capture={} compare={} touch_to_result={} cleanup_after_result={} rested={rest}",touch.duration_since(op_start).as_millis(),ready.duration_since(touch).as_millis(),captured.duration_since(ready).as_millis(),sample_at.duration_since(captured).as_millis(),reported.duration_since(touch).as_millis(),done.duration_since(reported).as_millis());
                if verify {
                    return emit(if rest { "power 2" } else { "power 0" });
                }
                let (code, id) = result.unwrap();
                emit("progress 20")?;
                return emit(&format!("result {code} {id}"));
            }
            let idle_timeout = if sensor_contact { 120 } else { 10 };
            self.wait(idle_timeout, |s| s.n.state == NState::Prepared)?;
            if sample.code == 3 {
                emit("retry")?;
            }
            if sample.code == 0 {
                let progress =
                    (20 * sample.total.saturating_sub(sample.remaining) / sample.total).min(19);
                if progress > stages {
                    stages = progress;
                    emit(&format!("progress {progress}"))?;
                }
            }
        }
        fail("contact limit exceeded")
    }
    /// A verification that failed on its contact, a finger lifted before
    /// the image, leaves the worker warm like one without a match. Whatever
    /// the worker says before it rests belongs to the failed attempt.
    fn rest_after_failure(&mut self) {
        if self.operation != "verify"
            || !self.config.warm
            || STOP.load(Ordering::Relaxed)
            || !match self.n.state {
                NState::Activating | NState::Prepared | NState::Capturing => true,
                NState::Sample => self.n.sample.is_some_and(|s| s.code != 0),
                _ => false,
            }
        {
            return;
        }
        let Some(native) = self.native.as_mut() else {
            return;
        };
        if native.eof || native.send("rest").is_err() {
            return;
        }
        let end = Instant::now() + Duration::from_secs(5);
        let mut said = std::mem::take(&mut native.buffer);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if !readable(native.output.as_raw_fd(), left.as_millis().min(200) as i32) {
                continue;
            }
            let mut b = [0u8; 1024];
            match native.output.read(&mut b) {
                Ok(n) if n > 0 && said.len() + n <= 4096 => said.extend_from_slice(&b[..n]),
                _ => return,
            }
            if said
                .split(|b| *b == b'\n')
                .any(|line| line == b"UFW1 resting")
            {
                self.native = None;
                return;
            }
        }
    }
    fn release_contact(&mut self) -> Result<()> {
        self.c.early_retry = false;
        self.c.state = CState::Finishing;
        self.c.released = true;
        // A finger that lifted first has ended the child already; its
        // record decides, so a closed control is not an error here.
        let _ = self.contact.as_mut().unwrap().send("finish");
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        let mut bad = false;
        if let Some(p) = self.contact.as_mut() {
            bad |= p.stop().is_err();
        }
        if let Some(p) = self.native.as_mut() {
            bad |= p.stop().is_err();
        }
        require(!bad, "child cleanup unconfirmed")
    }
}
fn main_inner() -> Result<()> {
    unsafe {
        let mut wake = [-1; 2];
        if libc::pipe2(wake.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) == 0 {
            STOP_WAKE_RD.store(wake[0], Ordering::Relaxed);
            STOP_WAKE_WR.store(wake[1], Ordering::Relaxed);
        }
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let args: Vec<_> = env::args().collect();
    require(args.len() >= 2 && args.len() <= 3, "invalid arguments")?;
    let op = &args[1];
    if op == "g6-resident" && args.len() == 2 {
        use std::os::unix::process::CommandExt;
        let config = configuration()?;
        require(
            config.worker == Path::new(PROGRAMS).join("g6-worker"),
            "not a G6 worker",
        )?;
        let firmware = config.firmware.ok_or("missing Goodix firmware")?;
        let error = std::process::Command::new(config.worker)
            .arg("serve")
            .arg(firmware)
            .exec();
        return fail(&format!("cannot start resident worker: {error}"));
    }
    require(
        matches!(
            op.as_str(),
            "probe" | "open" | "list" | "delete" | "enroll" | "verify"
        ),
        "unsupported operation",
    )?;
    let argument = if op == "delete" {
        require(
            args.len() == 3 && number(&args[2])? > 0,
            "invalid deletion id",
        )?;
        Some(args[2].clone())
    } else {
        require(args.len() == 2, "unexpected argument")?;
        None
    };
    let config = configuration()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(LOCK)
        .map_err(|_| "lock unavailable")?;
    require(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "fingerprint busy",
    )?;
    let mut bridge = Bridge::new(config, op, argument);
    let result = bridge.run();
    if result.is_err() {
        if let Some(touch) = bridge.touch_at {
            eprintln!(
                "fingerprint timing failed phase={:?} touch_elapsed_ms={}",
                bridge.n.state,
                touch.elapsed().as_millis()
            );
        }
        bridge.rest_after_failure();
    }
    let cleanup = bridge.close();
    if let Err(error) = &cleanup {
        eprintln!("fingerprint bridge cleanup: {error}");
    }
    result.and(cleanup)
}
fn main() {
    if let Err(error) = main_inner() {
        eprintln!("fingerprint bridge: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn denial_is_the_shallowest_deniald_below_the_leader() {
        // 1 greeter worker, 2 session script, 3 Denial, 5 a Denial nested in it
        let tree = |pid| match pid {
            1 => vec![2, 4],
            2 => vec![3],
            3 => vec![5],
            _ => vec![],
        };
        let deniald = |pid| pid == 3 || pid == 5;
        assert_eq!(shallowest(1, deniald, tree), vec![3]);
        // denial.service running deniald itself
        assert_eq!(shallowest(3, deniald, tree), vec![3]);
        // no Denial in the session, or two side by side
        assert!(shallowest(4, deniald, tree).is_empty());
        let two = shallowest(1, |pid| pid == 2 || pid == 4, tree);
        assert_eq!(two.len(), 2);
    }
    #[test]
    fn contact_requires_clean_withdrawal() {
        let mut c = Contact::new();
        assert!(c.record("DFP1 ready 1").is_err());
        c.record("DFP1 waiting").unwrap();
        c.record("DFP1 down 1").unwrap();
        c.state = CState::Presenting;
        c.record("DFP1 ready 1").unwrap();
        assert!(c.record("DFP1 lost 1").is_err());
        c.state = CState::Finishing;
        assert!(c.complete(true).is_err());
        c.record("DFP1 stopped 1 0").unwrap();
        assert!(c.complete(false).is_err());
        c.complete(true).unwrap();
    }
    fn sample() -> Native {
        let mut n = Native::new("verify", 5, false);
        n.record("UFW1 standby").unwrap();
        assert!(n.record("UFW1 prepared").is_err());
        n.state = NState::Activating;
        n.record("UFW1 prepared").unwrap();
        n.state = NState::Capturing;
        n.record("UFW1 sample 0 100 123 0").unwrap();
        n
    }
    #[test]
    fn result_requires_matching_sample_and_confirmed_cleanup() {
        let mut n = sample();
        assert!(n.record("UFF1 result 0 123").is_err());
        n.state = NState::Finishing;
        assert!(n.record("UFF1 result 0 123").is_err());
        n.record("UFW1 cleaned").unwrap();
        assert!(n.record("UFF1 result 0 124").is_err());
        n.record("UFF1 result 0 123").unwrap();
        assert!(n.complete(false).is_err());
        assert_eq!(n.complete(true).unwrap(), (0, 123));
    }
    #[test]
    fn verify_rejects_false_identifiers_and_list_duplicates() {
        let mut n = Native::new("verify", 5, false);
        n.state = NState::Capturing;
        assert!(n.record("UFW1 sample 1 0 123 0").is_err());
        let mut n = Native::new("list", 5, false);
        n.record("UFF1 item 1").unwrap();
        assert!(n.record("UFF1 item 1").is_err());
    }
    #[test]
    fn enrollment_retry_keeps_session_but_cannot_finish_early() {
        let mut n = Native::new("enroll", 5, false);
        n.record("UFW1 prepared").unwrap();
        n.state = NState::Capturing;
        n.record("UFW1 sample 3 100 0 0").unwrap();
        n.state = NState::Finishing;
        n.record("UFW1 idle").unwrap();
        n.state = NState::Capturing;
        n.record("UFW1 sample 0 2 123 3").unwrap();
        n.state = NState::Finishing;
        n.record("UFW1 cleaned").unwrap();
        assert!(n.record("UFF1 result 0 123").is_err());
    }
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fingerprint-bridge-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    /// Runs a verification against two scripted children, or a warm
    /// worker listening at `warm`. `@` in a script is its scratch directory.
    fn verify_with(name: &str, worker: &str, contact: &str) -> Result<()> {
        let result = verify_at(name, worker, contact, None);
        std::fs::remove_dir_all(scratch(name)).unwrap();
        result
    }
    fn verify_at(name: &str, worker: &str, contact: &str, warm: Option<&Path>) -> Result<()> {
        run_at(name, "verify", true, worker, contact, warm)
    }
    fn run_at(
        name: &str,
        operation: &str,
        warm_sensor: bool,
        worker: &str,
        contact: &str,
        warm: Option<&Path>,
    ) -> Result<()> {
        run_with_lift_policy(name, operation, warm_sensor, worker, contact, warm, false)
    }

    fn run_with_lift_policy(
        name: &str,
        operation: &str,
        warm_sensor: bool,
        worker: &str,
        contact: &str,
        warm: Option<&Path>,
        retry_early_lift: bool,
    ) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // A script written while another test forks is busy text for exec.
        static SCRIPTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = SCRIPTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch(name);
        let worker = worker.replace('@', dir.to_str().unwrap());
        let (script, worker) = (worker.as_str(), dir.join("worker"));
        std::fs::write(&worker, script).unwrap();
        let (script, contact) = (contact, dir.join("contact"));
        std::fs::write(&contact, script).unwrap();
        for path in [&worker, &contact] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let mut bridge = Bridge::new(
            Config {
                worker,
                firmware: Some(dir.join("firmware")),
                contact: Some(contact),
                presentation: None,
                warm: warm_sensor,
                templates: 5,
                project: None,
                area: "1264 2780 535 1928 195".into(),
            },
            operation,
            None,
        );
        // The mock contact does not use a live compositor presentation.
        bridge.retry_early_lift = retry_early_lift;
        bridge.control_fd = fds[0];
        bridge.warm = warm.map_or_else(|| dir.join("warm.sock"), Path::to_path_buf);
        let result = bridge.run();
        if result.is_err() {
            bridge.rest_after_failure();
        }
        let cleanup = bridge.close();
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        result.and(cleanup)
    }

    const WORKER: &str = "#!/bin/sh\necho 'UFW1 standby'\nread c; [ \"$c\" = activate ] || exit 2\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 0 100 123 0'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 123'\n";
    const HOLD: &str = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\nread c; [ \"$c\" = finish ] || exit 2\necho 'DFP1 stopped 1 0'\n";

    #[test]
    fn bridge_runs_both_children_and_requires_cleanup() {
        verify_with("hold", WORKER, HOLD).unwrap();
        // A worker that never says it captured still finishes at the sample.
        verify_with("plain", &WORKER.replace("echo 'UFW1 captured'\n", ""), HOLD).unwrap();
    }

    #[test]
    fn a_lift_ends_the_attempt_only_before_the_capture() {
        let lift = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\nread c; [ \"$c\" = finish ] || exit 2\necho 'DFP1 lost 1'\nexit 2\n";
        verify_with("lift", WORKER, lift).unwrap();
        let early = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\nsleep 0.1\necho 'DFP1 lost 1'\nexit 2\n";
        let slow = WORKER.replace(
            "read c; [ \"$c\" = capture ] || exit 2\n",
            "read c; [ \"$c\" = capture ] || exit 2\nsleep 0.3\n",
        );
        // No light: the sensor had the finger and its match stands.
        verify_with("early", &slow, early).unwrap();
        let miss = slow
            .replace("sample 0 100 123 0", "sample 1 100 0 0")
            .replace("= finish", "= rest");
        assert!(verify_with("early-miss", &miss, early).is_err());
        // Before the capture there is nothing the sensor could have read.
        let unread = WORKER.replace("echo 'UFW1 prepared'", "sleep 0.3; echo 'UFW1 prepared'");
        assert!(verify_with("unread", &unread, early).is_err());
    }

    #[test]
    fn touches_while_the_worker_loads_do_not_end_it() {
        let taps = HOLD.replace(
            "echo 'DFP1 down 1'\n",
            "for i in 1 2 3; do echo 'DFP1 down 1'; sleep 0.05; echo 'DFP1 up 1'; done\nsleep 0.4\necho 'DFP1 down 1'\n",
        );
        let loading = WORKER.replace("echo 'UFW1 standby'", "sleep 0.3; echo 'UFW1 standby'");
        verify_with("taps", &loading, &taps).unwrap();
        // A finger still held when the worker is up counts.
        verify_with("held", &loading, HOLD).unwrap();
        // Once asked for, a finger that lifts ends the attempt.
        let mut c = Contact::new();
        c.record("DFP1 waiting").unwrap();
        c.record("DFP1 down 1").unwrap();
        c.state = CState::Presenting;
        assert!(c.record("DFP1 up 1").is_err());
    }

    #[test]
    fn an_optical_sensor_needs_the_finger_for_its_image() {
        let mut c = Contact::new();
        c.state = CState::Ready;
        assert!(c.record("DFP1 lost 1").is_err());
        c.reading = true;
        c.record("DFP1 lost 1").unwrap();
        c.complete(false).unwrap();
    }

    #[test]
    fn without_a_match_the_worker_rests_and_the_bridge_leaves_it() {
        // It stays up after resting; the bridge must not wait for it.
        let rest = "#!/bin/sh\necho 'UFW1 standby'\nread c; [ \"$c\" = activate ] || exit 2\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 1 100 0 0'\nread c; [ \"$c\" = rest ] || exit 2\necho 'UFW1 resting'\nsleep 3\n";
        let start = Instant::now();
        verify_with("rest", rest, HOLD).unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        // A finger lifted before the image fails the attempt, and rests too.
        let early = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\necho 'DFP1 lost 1'\nexit 2\n";
        let lifted = "#!/bin/sh\necho 'UFW1 standby'\nread c; [ \"$c\" = activate ] || exit 2\necho 'UFW1 prepared'\nsleep 0.3\nread c; [ \"$c\" = capture ] && read c; [ \"$c\" = rest ] || exit 2\ntouch @/rested\necho 'UFW1 resting'\nsleep 3\n";
        assert!(verify_at("lifted", lifted, early, None).is_err());
        assert!(scratch("lifted").join("rested").exists());
        std::fs::remove_dir_all(scratch("lifted")).unwrap();
    }

    #[test]
    fn lift_during_enrollment_capture_keeps_session() {
        let dir = scratch("enroll-lift-capture");
        let contact = dir.to_string_lossy().into_owned();
        let contact_script = format!(
            "#!/bin/sh\nn=0\n[ -f \"{contact}/n\" ] && n=$(cat \"{contact}/n\")\n\
             n=$((n + 1))\necho \"$n\" > \"{contact}/n\"\n\
             echo 'DFP1 waiting'\necho 'DFP1 down 1'\n\
             read c; [ \"$c\" = present ] || exit 2\n\
             echo 'DFP1 ready 1'\n\
             if [ \"$n\" -eq 1 ]; then\n  sleep 0.05\n  echo 'DFP1 lost 1'\n  echo 'DFP1 stopped 1 1'\n  exit 2\nfi\n\
             read c; [ \"$c\" = finish ] || exit 2\n\
             echo 'DFP1 stopped 1 0'\n"
        );
        let worker = "#!/bin/sh\necho 'UFW1 prepared'\n\
                      read c; [ \"$c\" = capture ] || exit 2\nsleep 0.15\necho 'UFW1 captured'\necho 'UFW1 sample 3 1 0 2'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 idle'\n\
                      read c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 0 0 77 2'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 77'\n";
        let result = run_with_lift_policy(
            "enroll-lift-capture",
            "enroll",
            false,
            worker,
            &contact_script,
            None,
            true,
        );
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
    }

    #[test]
    fn early_contact_loss_during_enrollment_retries() {
        let dir = scratch("enroll-retry");
        let contact = dir.to_string_lossy().into_owned();
        let contact_script = format!(
            "#!/bin/sh\nn=0\n[ -f \"{contact}/n\" ] && n=$(cat \"{contact}/n\")\n\
             n=$((n + 1))\necho \"$n\" > \"{contact}/n\"\n\
             echo 'DFP1 waiting'\necho 'DFP1 down 1'\n\
             if [ \"$n\" -eq 1 ]; then\n  read c\n  echo 'DFP1 lost 1'\n  echo 'DFP1 stopped 1 1'\n  exit 2\nfi\n\
             if [ \"$n\" -eq 2 ]; then\n  echo 'DFP1 lost 1'\n  exit 1\nfi\n\
             read c; [ \"$c\" = present ] || exit 2\n\
             echo 'DFP1 ready 1'\n\
             read c; [ \"$c\" = finish ] || exit 2\n\
             echo 'DFP1 stopped 1 0'\n"
        );
        let worker = "#!/bin/sh\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 sample 0 0 77 1'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 77'\n";
        let result = run_with_lift_policy(
            "enroll-retry", "enroll", false, worker, &contact_script, None, true,
        );
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
    }

    #[test]
    fn a_sensor_that_is_not_warm_finishes_after_a_miss() {
        let miss = "#!/bin/sh\necho 'UFW1 standby'\nread c; [ \"$c\" = activate ] || exit 2\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 sample 1 100 0 0'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 1 0'\n";
        let result = run_at("cold", "verify", false, miss, HOLD, None);
        std::fs::remove_dir_all(scratch("cold")).unwrap();
        result.unwrap();
    }

    #[test]
    fn an_enrollment_finishes_only_after_the_contact_withdrew() {
        // The contact says it stopped only after a pause; the worker
        // records whether it had by the time it was told to finish.
        let contact = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\nread c; [ \"$c\" = finish ] || exit 2\nsleep 0.3\ntouch @/withdrawn\necho 'DFP1 stopped 1 0'\n";
        let worker = "#!/bin/sh\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 sample 0 0 77 1'\nread c; [ \"$c\" = finish ] || exit 2\n[ -e @/withdrawn ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 77'\n";
        let dir = scratch("enroll");
        let contact = contact.replace('@', dir.to_str().unwrap());
        let result = run_at("enroll", "enroll", false, worker, &contact, None);
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
    }

    #[test]
    fn an_enrollment_may_name_its_print_only_when_storing_it() {
        let contact = "#!/bin/sh\necho 'DFP1 waiting'\necho 'DFP1 down 1'\nread c; [ \"$c\" = present ] || exit 2\necho 'DFP1 ready 1'\nread c; [ \"$c\" = finish ] || exit 2\necho 'DFP1 stopped 1 0'\n";
        let worker = |id: u32| {
            format!("#!/bin/sh\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 sample 0 0 {id} 1'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 77'\n")
        };
        let assigned = run_at("assigned", "enroll", false, &worker(0), contact, None);
        let changed = run_at("changed", "enroll", false, &worker(78), contact, None);
        for name in ["assigned", "changed"] {
            std::fs::remove_dir_all(scratch(name)).unwrap();
        }
        assigned.unwrap();
        assert!(changed.is_err());
    }

    #[test]
    fn the_sensor_description_is_a_key_file() {
        let groups =
            key_file("# c\n[Sensor]\nId=a-b\nTemplates = 5\n\n[Calibration]\nFiles=x;y\n").unwrap();
        assert_eq!(groups["Sensor"]["Templates"], "5");
        assert_eq!(groups["Calibration"]["Files"], "x;y");
        assert!(key_file("Id=outside\n").is_err());
    }

    #[test]
    fn a_warm_worker_is_adopted_instead_of_starting_one() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;
        let dir = scratch("warm-socket");
        let path = dir.join("verify.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let warm = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut lines = BufReader::new(stream).lines();
            let mut say = |line: &str| writeln!(out, "{line}").unwrap();
            say("UFW1 standby");
            assert_eq!(lines.next().unwrap().unwrap(), "activate");
            say("UFW1 prepared");
            assert_eq!(lines.next().unwrap().unwrap(), "capture");
            say("UFW1 captured");
            say("UFW1 sample 0 100 123 0");
            assert_eq!(lines.next().unwrap().unwrap(), "finish");
            say("UFW1 cleaned");
            say("UFF1 result 0 123");
        });
        // The worker on disk would fail: only the warm one can succeed.
        verify_at("adopt", "#!/bin/sh\nexit 2\n", HOLD, Some(&path)).unwrap();
        warm.join().unwrap();
        std::fs::remove_dir_all(scratch("adopt")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sensor_contact_runs_verify_and_enroll_without_contact_child() {
        use std::os::unix::fs::PermissionsExt;
        for (name, op, script) in [
            (
                "sensor-verify",
                "verify",
                "#!/bin/sh\necho 'UFW1 standby'\necho 'UFW1 down'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 0 0 77 0'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 77'\n",
            ),
            (
                "sensor-enroll",
                "enroll",
                "#!/bin/sh\necho 'UFW1 prepared'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 0 1 0 2'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 idle'\nread c; [ \"$c\" = capture ] || exit 2\necho 'UFW1 captured'\necho 'UFW1 sample 0 0 0 2'\nread c; [ \"$c\" = finish ] || exit 2\necho 'UFW1 cleaned'\necho 'UFF1 result 0 99'\n",
            ),
        ] {
            let dir = scratch(name);
            let worker = dir.join("worker");
            std::fs::write(&worker, script).unwrap();
            std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut fds = [0; 2];
            assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
            let mut bridge = Bridge::new(
                Config {
                    worker,
                    firmware: None,
                    contact: None,
                    presentation: None,
                    warm: false,
                    templates: 5,
                    project: None,
                    area: String::new(),
                },
                op,
                None,
            );
            bridge.control_fd = fds[0];
            let result = bridge.run();
            let cleanup = bridge.close();
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            std::fs::remove_dir_all(&dir).unwrap();
            result.and(cleanup).unwrap();
        }
    }
}
