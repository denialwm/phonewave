//! steinerd: the phone's sensors from the Snapdragon Sensor Core, over QMI
//! on QRTR, offered on D-Bus.

use std::fs;
use std::path::{Path, PathBuf};

pub mod bus;
pub mod daemon;
pub mod frame;
pub mod fusion;
pub mod iio;
pub mod magcal;
pub mod orientation;
pub mod pb;
pub mod qmi;
pub mod qrtr;
pub mod ssc;
pub mod usf;

fn tail_file(name: &str) -> Option<PathBuf> {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    Some(
        Path::new("/usr/lib/modules")
            .join(release.trim())
            .join(name),
    )
}
