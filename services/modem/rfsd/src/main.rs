//! rfsd: the remote file system of a Samsung Shannon modem. The modem keeps
//! no files of its own: over its RFS port it opens, reads and writes the
//! AP's, its NV and its efs files and the carrier configurations it loads.
//! Usage: rfsd PORT, with RFSD_IMAGES and RFSD_EFS set (rfsd@.service).

mod files;
mod proto;
mod server;

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use files::Store;
use server::{Port, Server};

struct Device(File);

impl Port for Device {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        trace('>', frame);
        let n = self.0.write(frame)?;
        if n != frame.len() {
            return Err(io::Error::other(format!(
                "{n} of {} bytes sent",
                frame.len()
            )));
        }
        Ok(())
    }
}

/// With RFSD_TRACE set, logs each frame's first bytes.
fn trace(dir: char, frame: &[u8]) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| env::var_os("RFSD_TRACE").is_some()) {
        return;
    }
    let head: String = frame.iter().take(40).map(|b| format!("{b:02x}")).collect();
    eprintln!("rfsd: {dir} {} bytes {head}", frame.len());
}

/// The errors of a port whose modem went away.
fn gone(e: &io::Error) -> bool {
    // EIO, ENXIO, ENODEV.
    matches!(e.raw_os_error(), Some(5 | 6 | 19))
}

fn var(name: &str) -> Result<PathBuf, String> {
    env::var_os(name)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{name} is not set"))
}

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let (Some(port), None) = (args.next(), args.next()) else {
        return Err("usage: rfsd PORT".into());
    };
    let images = var("RFSD_IMAGES")?;
    let efs = var("RFSD_EFS")?;
    // systemd's StateDirectory=.
    let state = env::var_os("STATE_DIRECTORY")
        .map(|s| PathBuf::from(s.to_string_lossy().split(':').next().unwrap_or_default()))
        .unwrap_or_else(|| PathBuf::from("/var/lib/rfsd"));
    if !files::is_mount(&efs) {
        return Err(format!("{} is not mounted", efs.display()));
    }
    let store = Store::open(&images, &efs, &state)
        .map_err(|e| format!("{}, {}: {e}", images.display(), state.display()))?;
    let dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&port)
        .map_err(|e| format!("{}: {e}", port.to_string_lossy()))?;
    let mut rx = dev
        .try_clone()
        .map_err(|e| format!("{}: {e}", port.to_string_lossy()))?;
    let mut srv = Server::new(Device(dev), store);
    eprintln!(
        "rfsd: serving {}: images {}, efs copy and NV in {}",
        port.to_string_lossy(),
        images.display(),
        state.display()
    );
    let mut buf = vec![0u8; 4096];
    loop {
        let r = match rx.read(&mut buf) {
            Ok(0) => Err(io::Error::from_raw_os_error(5)),
            Ok(n) => {
                trace('<', &buf[..n]);
                srv.handle(&buf[..n])
            }
            Err(e) => Err(e),
        };
        match r {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if gone(&e) => {
                eprintln!("rfsd: the port went away ({e})");
                return Ok(());
            }
            Err(e) => return Err(format!("{}: {e}", port.to_string_lossy())),
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rfsd: {e}");
            ExitCode::FAILURE
        }
    }
}
