//! rfsd: the remote file system of a Samsung Shannon modem. The modem keeps
//! no files of its own: over its RFS port it opens, reads and writes the
//! AP's, its NV and its efs files and the carrier configurations it loads.
//! Usage: rfsd [--trace] PORT (rfsd@.service). Where the modem's files are
//! comes from the phone's boot image tail, `rfsd.conf`.

mod files;
mod proto;
mod server;

use std::env;
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// With --trace, each frame's first bytes are logged.
static TRACE: AtomicBool = AtomicBool::new(false);

fn trace(dir: char, frame: &[u8]) {
    if !TRACE.load(Ordering::Relaxed) {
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

/// The phone's `rfsd.conf`, in its boot image tail: `images=` the folder
/// holding the CP image and the carrier configurations, `efs=` the stock efs
/// the NV copy starts from. `#` starts a comment.
struct Conf {
    images: PathBuf,
    efs: PathBuf,
}

impl Conf {
    fn parse(text: &str) -> Result<Conf, String> {
        let (mut images, mut efs) = (None, None);
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("images", v)) => images = Some(PathBuf::from(v)),
                Some(("efs", v)) => efs = Some(PathBuf::from(v)),
                _ => return Err(format!("not understood: {line}")),
            }
        }
        Ok(Conf {
            images: images.ok_or("no images=")?,
            efs: efs.ok_or("no efs=")?,
        })
    }

    fn read() -> Result<Conf, String> {
        let path = if let Some(dir) = env::var_os("CREDENTIALS_DIRECTORY") {
            PathBuf::from(dir).join("rfsd.conf")
        } else {
            // Direct invocation outside the sandboxed systemd service.
            let release = fs::read_to_string("/proc/sys/kernel/osrelease")
                .map_err(|e| format!("kernel release: {e}"))?;
            PathBuf::from("/usr/lib/modules")
                .join(release.trim())
                .join("rfsd.conf")
        };
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Conf::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

fn run() -> Result<(), String> {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--trace") {
        TRACE.store(true, Ordering::Relaxed);
        args.remove(0);
    }
    let [port] = &args[..] else {
        return Err("usage: rfsd [--trace] PORT".into());
    };
    let Conf { images, efs } = Conf::read()?;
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
        .open(port)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_conf() {
        let conf =
            Conf::parse("# Pixel 6\nimages = /run/a/images\nefs=/run/a/efs # stock\n").unwrap();
        assert_eq!(conf.images, PathBuf::from("/run/a/images"));
        assert_eq!(conf.efs, PathBuf::from("/run/a/efs"));
        assert!(Conf::parse("images=/x\n").is_err());
        assert!(Conf::parse("images=/x\nefs=/y\nother=1\n").is_err());
    }
}
