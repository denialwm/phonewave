//! braun: the camera service. `braun --cpu` previews without Vulkan.

use std::process::ExitCode;

use braun::{bus, session};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--cpu") => session::cpu_only(),
        Some(other) => {
            eprintln!("braun: unknown argument {other}; usage: braun [--cpu]");
            return ExitCode::from(2);
        }
    }
    let _connection = match bus::serve() {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("braun: D-Bus: {error}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("braun: on the system bus");
    // Find the cameras now, so the first client does not wait for it.
    session::cameras(false);
    loop {
        std::thread::park();
    }
}
