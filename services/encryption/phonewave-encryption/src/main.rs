//! `phonewave-encryption serve` is the service; the other commands are
//! root's tools. PINs come on stdin, one a line, never through argv, the
//! environment or the journal.

mod pam;

use std::ffi::{CStr, CString};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use phonewave_encryption::migrate::{self, Moved};
use phonewave_encryption::protocol::{
    self, HAS_PIN, HELD, Op, REPLY_SIZE, Reply, SET_UP, UNLOCKED,
};
use phonewave_encryption::service::{Caller, LOCKED_MARKER, Service};
use phonewave_encryption::store::Store;
use phonewave_encryption::{SOCKET, STATE_DIRECTORY};
use zeroize::Zeroizing;

const USAGE: &str = "usage: phonewave-encryption serve
       phonewave-encryption status
       phonewave-encryption setup             (the PIN on stdin)
       phonewave-encryption unlock            (the PIN on stdin)
       phonewave-encryption change            (the current PIN, then the new one, on stdin)
       phonewave-encryption migrate FOLDER... (moves plain folders under the key)
       phonewave-encryption finish FOLDER...  (deletes the plain originals)
       phonewave-encryption rollback FOLDER   (puts the plain original back)";

struct Peer {
    uid: u32,
}

impl Peer {
    fn of(stream: &UnixStream) -> io::Result<Self> {
        // SAFETY: ucred is plain data.
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: peer and size describe valid writable storage.
        if unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut peer).cast(),
                &raw mut size,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { uid: peer.uid })
    }

    fn name(&self) -> Option<CString> {
        // SAFETY: passwd is plain data.
        let mut record: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; 16384];
        // SAFETY: record, buffer and result stay valid through the call.
        let failed = unsafe {
            libc::getpwuid_r(
                self.uid,
                &raw mut record,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        (failed == 0 && !result.is_null() && !record.pw_name.is_null())
            // SAFETY: getpwuid_r filled a NUL-terminated name into `buffer`.
            .then(|| unsafe { CStr::from_ptr(record.pw_name) }.to_owned())
    }
}

impl Caller for Peer {
    fn uid(&self) -> u32 {
        self.uid
    }

    fn password_matches(&self, password: &[u8]) -> Result<bool, String> {
        match self.name() {
            Some(name) => pam::check(&name, password),
            None => Ok(false),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// The listening socket systemd passes as descriptor 3.
fn listener() -> io::Result<UnixListener> {
    let ours = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        == Some(std::process::id());
    if !ours || std::env::var("LISTEN_FDS").as_deref() != Ok("1") {
        return Err(io::Error::other(
            "start it from phonewave-encryption.socket",
        ));
    }
    // SAFETY: systemd hands over descriptor 3, a listening socket this process owns.
    Ok(unsafe { UnixListener::from_raw_fd(3) })
}

/// Tells systemd the service is ready: the marker is right from here on.
fn notify_ready() {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let Ok(socket) = std::os::unix::net::UnixDatagram::unbound() else {
        return;
    };
    let _ = socket.send_to(b"READY=1", PathBuf::from(path));
}

fn serve() -> io::Result<()> {
    let listener = listener()?;
    let mut service = Service::new(Store::at(STATE_DIRECTORY), LOCKED_MARKER);
    service.start()?;
    notify_ready();
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("phonewave-encryption: {error}");
                continue;
            }
        };
        if let Err(error) = answer(&mut service, &mut stream) {
            eprintln!("phonewave-encryption: {error}");
        }
    }
    Ok(())
}

fn answer(service: &mut Service, stream: &mut UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let peer = Peer::of(stream)?;
    let reply = match protocol::read_request(stream)? {
        Some(request) => {
            let reply = service.handle(&request, &peer, now_ms())?;
            let outcome = match (request.op, reply.status) {
                (Op::Status, _) => None,
                (_, 0) => Some("done"),
                (_, status) if status == -libc::EACCES => Some("refused"),
                (_, status) if status == -libc::EAGAIN => Some("waiting"),
                _ => Some("failed"),
            };
            if let Some(outcome) = outcome {
                eprintln!(
                    "phonewave-encryption: {:?} for uid {}: {outcome}",
                    request.op, peer.uid
                );
            }
            reply
        }
        None => {
            let (flags, pin_length) = service.status();
            Reply {
                status: -libc::EINVAL,
                wait_ms: 0,
                flags,
                pin_length,
            }
        }
    };
    stream.write_all(&reply.encode())
}

fn call(op: Op, first: &[u8], second: &[u8]) -> io::Result<Reply> {
    let mut stream = UnixStream::connect(SOCKET)?;
    stream.write_all(&protocol::request(op, first, second))?;
    let mut bytes = [0u8; REPLY_SIZE];
    stream.read_exact(&mut bytes)?;
    Reply::decode(&bytes).ok_or_else(|| io::Error::other("an invalid reply"))
}

/// One secret line from stdin, without echo on a terminal.
fn secret(prompt: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    let stdin = io::stdin();
    // SAFETY: termios is plain data, filled by tcgetattr.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: descriptor 0 and valid storage.
    let terminal = unsafe { libc::isatty(0) == 1 && libc::tcgetattr(0, &raw mut saved) == 0 };
    if terminal {
        eprint!("{prompt}: ");
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: as above.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw const quiet) };
    }
    let mut line = Zeroizing::new(Vec::new());
    let read = stdin.lock().read_until(b'\n', &mut line);
    if terminal {
        // SAFETY: restores the settings read above.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw const saved) };
        eprintln!();
    }
    read?;
    while line
        .last()
        .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
    {
        line.pop();
    }
    Ok(line)
}

fn describe(flags: u32, pin_length: u32) -> String {
    if flags & SET_UP == 0 {
        return "not set up".into();
    }
    let mut words = vec![
        if flags & UNLOCKED != 0 {
            "unlocked"
        } else {
            "locked"
        }
        .to_owned(),
    ];
    words.push(if flags & HAS_PIN != 0 {
        format!("a {pin_length}-digit PIN")
    } else {
        "PIN off".to_owned()
    });
    if flags & HELD != 0 {
        words.push("key held".to_owned());
    }
    words.join(", ")
}

fn outcome(reply: Reply) -> Result<(), String> {
    match reply.status {
        0 => {
            println!("{}", describe(reply.flags, reply.pin_length));
            Ok(())
        }
        status if status == -libc::EACCES => Err("wrong PIN".into()),
        status if status == -libc::EAGAIN => Err(format!(
            "too many wrong PINs: wait {} s",
            reply.wait_ms.div_ceil(1000)
        )),
        status if status == -libc::ENOENT => Err("not set up".into()),
        status if status == -libc::EEXIST => Err("already set up".into()),
        status if status == -libc::EPERM => Err("only root sets it up".into()),
        status => Err(io::Error::from_raw_os_error(-status).to_string()),
    }
}

fn folders(arguments: &[String]) -> Result<Vec<PathBuf>, String> {
    if arguments.is_empty() {
        return Err(USAGE.into());
    }
    Ok(arguments.iter().map(PathBuf::from).collect())
}

fn run(arguments: &[String]) -> Result<(), String> {
    let text = |error: io::Error| error.to_string();
    let command = arguments.first().map(String::as_str).unwrap_or_default();
    let rest = arguments.get(1..).unwrap_or_default();
    match command {
        "serve" => serve().map_err(text),
        "status" => outcome(call(Op::Status, &[], &[]).map_err(text)?),
        "setup" | "unlock" => {
            let pin = secret("PIN").map_err(text)?;
            if command == "setup" {
                let again = secret("PIN again").map_err(text)?;
                if *pin != *again {
                    return Err("the PINs differ".into());
                }
            }
            let op = if command == "setup" {
                Op::Setup
            } else {
                Op::Unlock
            };
            outcome(call(op, &pin, &[]).map_err(text)?)
        }
        "change" => {
            let current = secret("current PIN").map_err(text)?;
            let desired = secret("new PIN").map_err(text)?;
            outcome(call(Op::Change, &current, &desired).map_err(text)?)
        }
        "migrate" | "finish" | "rollback" => {
            let state = Store::at(STATE_DIRECTORY)
                .load()
                .map_err(text)?
                .ok_or("not set up: run setup first")?;
            // Out of every folder this moves.
            std::env::set_current_dir("/").map_err(text)?;
            let folders = folders(rest)?;
            if command == "migrate" {
                return migrate::migrate(&folders, &state, |folder, moved| {
                    let shown = folder.display();
                    match moved {
                        Moved::Already => println!("{shown}: already encrypted"),
                        Moved::Resumed => {
                            println!("{shown}: encrypted; the original is {shown}.plain")
                        }
                        Moved::Done => println!(
                            "{shown}: encrypted; the original stays as {shown}.plain until `finish {shown}`"
                        ),
                    }
                })
                .map_err(text);
            }
            for folder in folders {
                let shown = folder.display();
                match command {
                    "finish" => {
                        migrate::finish(&folder, &state).map_err(text)?;
                        println!("{shown}: no plain copy left");
                    }
                    _ => {
                        migrate::rollback(&folder, &state).map_err(text)?;
                        println!("{shown}: plain again; the encrypted folder is {shown}.encrypted");
                    }
                }
            }
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() {
    // SAFETY: geteuid and prctl take scalar arguments.
    if unsafe { libc::geteuid() } != 0 || unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0 {
        eprintln!("phonewave-encryption: must run as root");
        std::process::exit(2);
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = run(&arguments) {
        eprintln!("phonewave-encryption: {error}");
        std::process::exit(1);
    }
}
