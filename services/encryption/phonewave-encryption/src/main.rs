//! `phonewave-encryption serve` is the service; the other commands are
//! root's tools. PINs and recovery keys come on stdin, one a line, never
//! through argv, the environment or the journal.

mod pam;

use std::ffi::{CStr, CString};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use phonewave_encryption::migrate::{self, Moved};
use phonewave_encryption::protect;
use phonewave_encryption::protocol::{
    self, HARDWARE_KEYMINT, HAS_PIN, HAS_RECOVERY, HELD, Op, REPLY_SIZE, Reply, SET_UP, TRUSTZONE,
    UNLOCKED,
};
use phonewave_encryption::service::{Caller, LOCKED_MARKER, Service};
use phonewave_encryption::store::{self, Store};
use phonewave_encryption::{SOCKET, STATE_DIRECTORY};
use zeroize::Zeroizing;

const USAGE: &str = "usage: phonewave-encryption serve
       phonewave-encryption status
       phonewave-encryption setup [--without-trustzone] [--recovery-key | --no-recovery-key]
                                              (status 3: TrustZone did not take the key;
                                              4: the phone has no TrustZone, and it was
                                              neither confirmed nor --without-trustzone)
       phonewave-encryption unlock            (the PIN on stdin)
       phonewave-encryption change            (the current PIN, then the new one, on stdin)
       phonewave-encryption reseal-tee [--recovery-key | --no-recovery-key]
                                              (reseals the existing key under TrustZone KeyMint)
       phonewave-encryption confirm-tee       (deletes state.pre-tee now; a TrustZone unlock
                                              after a restart deletes it by itself)
       phonewave-encryption recover           (unlocks with the 48-digit recovery key on stdin)
       phonewave-encryption recovery-key [--remove]
                                              (generates or removes the optional recovery key)
       phonewave-encryption migrate FOLDER... (moves plain folders under the key)
       phonewave-encryption finish FOLDER...  (deletes the plain originals)
       phonewave-encryption rollback FOLDER   (puts the plain original back)
       phonewave-encryption protect           (moves the phone's own folders that keep the
                                              person's data, as packages name them in
                                              /usr/lib/phonewave-encryption/folders.d, under
                                              the key; the key must be held)
       phonewave-encryption unlocked          (what waited for the key, once it opens the
                                              folders: phonewave-encryption-unlocked.service)";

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
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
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
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    stream.write_all(&protocol::request(op, first, second))?;
    let mut bytes = [0u8; REPLY_SIZE];
    stream.read_exact(&mut bytes)?;
    Reply::decode(&bytes).ok_or_else(|| io::Error::other("an invalid reply"))
}

fn stdin_is_tty() -> bool {
    // SAFETY: descriptor 0 is always stdin.
    unsafe { libc::isatty(0) == 1 }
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

fn ask_yes_no(question: &str) -> io::Result<bool> {
    eprint!("{question} [y/N]: ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryChoice {
    Ask,
    Yes,
    No,
}

fn parse_recovery_flag(args: &[String]) -> Result<RecoveryChoice, String> {
    match args {
        [] => Ok(RecoveryChoice::Ask),
        [flag] if flag == "--recovery-key" => Ok(RecoveryChoice::Yes),
        [flag] if flag == "--no-recovery-key" => Ok(RecoveryChoice::No),
        _ => Err(USAGE.into()),
    }
}

/// Asked at a terminal: without TrustZone the PIN alone seals the key.
fn confirm_without_trustzone() -> Result<bool, String> {
    if !stdin_is_tty() {
        return Ok(false);
    }
    ask_yes_no(
        "This phone has no TrustZone, or no driver for it, to keep the key: the PIN alone would seal it, and someone who has the phone and time could find the PIN by trying. Set it up anyway?",
    )
    .map_err(|e| e.to_string())
}

fn maybe_create_recovery_key(choice: RecoveryChoice) -> Result<(), String> {
    let want = match choice {
        RecoveryChoice::Yes => true,
        RecoveryChoice::No => false,
        RecoveryChoice::Ask => {
            if !stdin_is_tty() {
                eprintln!(
                    "No recovery key generated (non-interactive). Run `phonewave-encryption recovery-key` while unlocked to create one."
                );
                return Ok(());
            }
            ask_yes_no(
                "Do you want a recovery key generated to recover your encrypted folders if TrustZone state is lost (for example, Android on another slot wiping Gatekeeper or firmware resetting KeyMint)?",
            )
            .map_err(|e| e.to_string())?
        }
    };
    if !want {
        return Ok(());
    }
    create_and_print_recovery_key()
}

fn create_and_print_recovery_key() -> Result<(), String> {
    let key = store::generate_recovery_key().map_err(|e| e.to_string())?;
    let reply = call(Op::SetRecovery, key.as_bytes(), &[]).map_err(|e| e.to_string())?;
    if reply.status != 0 {
        return outcome(reply);
    }
    println!("\nRecovery key (48 digits):");
    println!("  {}", key.as_str());
    println!(
        "\nMove this recovery key off the phone now (write it down or save it on another device).\nDo not leave a copy on the phone. It will not be shown again."
    );
    Ok(())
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
    if flags & HARDWARE_KEYMINT != 0 {
        words.push("TrustZone KeyMint".to_owned());
    }
    if flags & HAS_RECOVERY != 0 {
        words.push("recovery key set".to_owned());
    }
    if flags & HELD != 0 {
        words.push("key held".to_owned());
    }
    if Store::at(STATE_DIRECTORY).has_pre_tee_backup() {
        words.push("pre-TEE backup kept".to_owned());
    }
    words.join(", ")
}

fn outcome(reply: Reply) -> Result<(), String> {
    match reply.status {
        0 => {
            println!("{}", describe(reply.flags, reply.pin_length));
            Ok(())
        }
        status if status == -libc::EACCES => Err("wrong PIN or recovery key".into()),
        status if status == -libc::EAGAIN => Err(format!(
            "too many wrong attempts: wait {} s",
            reply.wait_ms.div_ceil(1000)
        )),
        status if status == -libc::ENOENT => {
            Err("not set up (or no recovery key configured)".into())
        }
        status if status == -libc::EEXIST => Err("already set up".into()),
        status if status == -libc::EPERM => Err("only root may run this operation".into()),
        status if status == -libc::ENOKEY => {
            Err("the encryption key is not held in memory (unlock first)".into())
        }
        status if status == -libc::ENODEV => {
            Err("TrustZone KeyMint or Gatekeeper socket is not available".into())
        }
        status if status == -libc::EKEYREJECTED => {
            Err("TrustZone did not take the key: nothing was set up".into())
        }
        status => Err(io::Error::from_raw_os_error(-status).to_string()),
    }
}

fn folders(arguments: &[String]) -> Result<Vec<PathBuf>, String> {
    if arguments.is_empty() {
        return Err(USAGE.into());
    }
    Ok(arguments.iter().map(PathBuf::from).collect())
}

/// One move of the phone's own folders at a time: setup's and an unlock's.
fn protect_lock() -> Result<std::fs::File, String> {
    let path = Path::new(SOCKET).with_file_name("protect.lock");
    let file =
        std::fs::File::create(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    // SAFETY: a valid descriptor; flock takes scalar arguments.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(file)
}

/// Moves the folders packages name under the key; the ones left say why.
fn protect_folders(state: &store::State) -> Result<Vec<protect::Folder>, String> {
    std::env::set_current_dir("/").map_err(|error| error.to_string())?;
    let folders = protect::load(Path::new(protect::FOLDERS)).map_err(|error| error.to_string())?;
    let _lock = protect_lock()?;
    let left = protect::protect(&folders, state).map_err(|error| error.to_string())?;
    if !left.is_empty() {
        eprintln!(
            "phonewave-encryption: {} folders stay plain until a later unlock",
            left.len()
        );
    }
    Ok(folders)
}

fn run(arguments: &[String]) -> Result<(), String> {
    let text = |error: io::Error| error.to_string();
    let command = arguments.first().map(String::as_str).unwrap_or_default();
    let rest = arguments.get(1..).unwrap_or_default();
    match command {
        "serve" => serve().map_err(text),
        "status" => outcome(call(Op::Status, &[], &[]).map_err(text)?),
        "setup" => {
            let without_trustzone = rest.iter().any(|flag| flag == "--without-trustzone");
            let recovery: Vec<String> = rest
                .iter()
                .filter(|flag| *flag != "--without-trustzone")
                .cloned()
                .collect();
            let choice = parse_recovery_flag(&recovery)?;
            let status = call(Op::Status, &[], &[]).map_err(text)?;
            if status.flags & SET_UP != 0 {
                return Err("already set up".into());
            }
            if status.flags & TRUSTZONE == 0 && !without_trustzone && !confirm_without_trustzone()?
            {
                // Its own status, so the phone's setup can ask the person.
                eprintln!(
                    "phonewave-encryption: this phone has no TrustZone to keep the key: nothing was set up"
                );
                std::process::exit(4);
            }
            let pin = secret("PIN").map_err(text)?;
            let again = secret("PIN again").map_err(text)?;
            if *pin != *again {
                return Err("the PINs differ".into());
            }
            let reply = call(Op::Setup, &pin, &[]).map_err(text)?;
            if reply.status == -libc::EKEYREJECTED {
                // Its own status, so the phone's setup can ask the person.
                eprintln!(
                    "phonewave-encryption: TrustZone did not take the key: nothing was set up"
                );
                std::process::exit(3);
            }
            outcome(reply)?;
            if reply.flags & HARDWARE_KEYMINT != 0 || choice == RecoveryChoice::Yes {
                maybe_create_recovery_key(choice)?;
            }
            Ok(())
        }
        "unlock" => {
            let pin = secret("PIN").map_err(text)?;
            outcome(call(Op::Unlock, &pin, &[]).map_err(text)?)
        }
        "change" => {
            let current = secret("current PIN").map_err(text)?;
            let desired = secret("new PIN").map_err(text)?;
            outcome(call(Op::Change, &current, &desired).map_err(text)?)
        }
        "reseal-tee" => {
            let choice = parse_recovery_flag(rest)?;
            let pin = secret("PIN").map_err(text)?;
            let reply = call(Op::ResealTee, &pin, &[]).map_err(text)?;
            outcome(reply)?;
            eprintln!(
                "The seal from before is kept at {STATE_DIRECTORY}/state.pre-tee until the PIN unlocks the phone through TrustZone after a restart (or `phonewave-encryption confirm-tee`)."
            );
            maybe_create_recovery_key(choice)
        }
        "confirm-tee" => {
            if !rest.is_empty() {
                return Err(USAGE.into());
            }
            let reply = call(Op::Status, &[], &[]).map_err(text)?;
            if reply.status != 0 {
                return outcome(reply);
            }
            if reply.flags & HARDWARE_KEYMINT == 0 || reply.flags & UNLOCKED == 0 {
                return Err(
                    "refusing to delete pre-TEE backup: the phone must be unlocked with a TrustZone KeyMint seal first"
                        .into(),
                );
            }
            if Store::at(STATE_DIRECTORY)
                .remove_pre_tee_backup()
                .map_err(text)?
            {
                println!("removed {STATE_DIRECTORY}/state.pre-tee");
            } else {
                println!("no pre-TEE backup present");
            }
            Ok(())
        }
        "recover" => {
            if !rest.is_empty() {
                return Err(USAGE.into());
            }
            let recovery = secret("48-digit recovery key").map_err(text)?;
            outcome(call(Op::Recover, &recovery, &[]).map_err(text)?)
        }
        "recovery-key" => match rest {
            [] => create_and_print_recovery_key(),
            [flag] if flag == "--remove" => outcome(call(Op::SetRecovery, &[], &[]).map_err(text)?),
            _ => Err(USAGE.into()),
        },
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
        "protect" => {
            if !rest.is_empty() {
                return Err(USAGE.into());
            }
            let state = Store::at(STATE_DIRECTORY)
                .load()
                .map_err(text)?
                .ok_or("not set up: run setup first")?;
            protect_folders(&state).map(|_| ())
        }
        "unlocked" => {
            if !rest.is_empty() {
                return Err(USAGE.into());
            }
            let Some(state) = Store::at(STATE_DIRECTORY).load().map_err(text)? else {
                return Ok(());
            };
            if Path::new(LOCKED_MARKER).exists() {
                return Ok(());
            }
            // The units start whatever the moves did: each folder that
            // could not move is still readable, as plain.
            let folders = protect_folders(&state).unwrap_or_else(|error| {
                eprintln!("phonewave-encryption: {error}");
                protect::load(Path::new(protect::FOLDERS)).unwrap_or_default()
            });
            for unit in protect::units(&folders) {
                protect::wake(unit);
            }
            protect::flush_journal();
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
