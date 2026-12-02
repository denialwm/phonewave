//! Holds the built-in panels at the stylus' rate through Denial's control
//! socket (`refresh.hold`), which switches only where the panel does so
//! without a modeset. Without Denial nothing happens.

use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};
use stylus_link::hold_request;

/// Every user's Denial control socket, `/run/user/UID/denial/control.sock`.
fn sockets() -> Vec<PathBuf> {
    let Ok(users) = fs::read_dir("/run/user") else {
        return Vec::new();
    };
    users
        .flatten()
        .map(|user| user.path().join("denial/control.sock"))
        .filter(|socket| socket.exists())
        .collect()
}

fn send(socket: &PathBuf, request: &str) -> io::Result<String> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(format!("{request}\n").as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    Ok(reply)
}

/// Holds every Denial session's built-in panels at `millihertz`, or lets
/// them go for None.
pub fn hold(millihertz: Option<u32>) -> Vec<String> {
    let request = hold_request(millihertz);
    sockets()
        .iter()
        .map(|socket| match send(socket, &request) {
            Ok(reply) if reply.contains(r#""ok":true"#) => format!("{}: ok", socket.display()),
            Ok(reply) => format!("{}: {}", socket.display(), reply.trim_end()),
            Err(e) => format!("{}: {e}", socket.display()),
        })
        .collect()
}
