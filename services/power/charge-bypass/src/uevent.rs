//! What the kernel says when a device changes: its uevents.
//!
//! The kernel tells every listener of its uevent socket when a power supply
//! changes (a charger plugged or unplugged, the charge level, the charge
//! behaviour) and when a display connector does (a monitor plugged in). The
//! daemon looks again at each of those instead of looking every few seconds,
//! so that it reacts at once and sleeps the rest of the time.
//!
//! A message is `ACTION@DEVPATH`, then `KEY=VALUE` lines, each ended by a
//! zero byte. Messages that libudev sends again to its own listeners go to
//! another group, which this does not join.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// The subsystems whose changes the daemon looks at.
const WATCHED: [&str; 2] = ["power_supply", "drm"];

/// The kernel's own uevents, as opposed to libudev's.
const KERNEL_GROUP: u32 = 1;

/// Whether a uevent is one the daemon should look again for: a power supply
/// or a display connector that changed.
#[must_use]
pub fn matters(message: &[u8]) -> bool {
    let mut fields = message.split(|byte| *byte == 0);
    // The header is ACTION@DEVPATH; libudev's messages start otherwise.
    if !fields.next().is_some_and(|header| header.contains(&b'@')) {
        return false;
    }
    fields.any(|field| {
        field
            .strip_prefix(b"SUBSYSTEM=")
            .is_some_and(|subsystem| WATCHED.iter().any(|w| w.as_bytes() == subsystem))
    })
}

/// A socket that hears the kernel's uevents.
pub struct Listener {
    socket: OwnedFd,
}

impl Listener {
    /// Joins the kernel's uevents. Anyone may listen; it needs no privilege.
    ///
    /// # Errors
    ///
    /// When the kernel offers no uevent socket, or the sandbox refuses
    /// netlink.
    pub fn open() -> io::Result<Self> {
        // SAFETY: socket(2) with constant arguments; the result is checked.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                libc::NETLINK_KOBJECT_UEVENT,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a socket just opened, owned by nothing else.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sockaddr_nl is plain data, all zeros is a valid start.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = KERNEL_GROUP;
        // SAFETY: the address is a sockaddr_nl of the size given.
        let bound = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                std::ptr::from_ref(&address).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { socket })
    }

    /// Waits for the next uevent and returns it. A burst the socket could
    /// not keep (`ENOBUFS`) is returned as an empty message: something
    /// changed, and what is not known.
    ///
    /// # Errors
    ///
    /// When the socket fails otherwise.
    pub fn next(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: the buffer is writable for its whole length.
            let read = unsafe {
                libc::recv(
                    self.socket.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if read >= 0 {
                return Ok(read as usize);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ENOBUFS) => return Ok(0),
                _ => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(lines: &[&str]) -> Vec<u8> {
        lines
            .iter()
            .flat_map(|l| [l.as_bytes(), b"\0"].concat())
            .collect()
    }

    #[test]
    fn a_power_supply_or_a_connector_matters() {
        assert!(matters(&message(&[
            "change@/devices/platform/pmic-glink/power_supply/qcom-battmgr-bat",
            "ACTION=change",
            "SUBSYSTEM=power_supply",
            "POWER_SUPPLY_CAPACITY=77",
        ])));
        assert!(matters(&message(&[
            "change@/devices/platform/display/drm/card0",
            "ACTION=change",
            "SUBSYSTEM=drm",
            "HOTPLUG=1",
        ])));
    }

    #[test]
    fn other_devices_do_not() {
        assert!(!matters(&message(&[
            "add@/devices/virtual/net/wlan0",
            "ACTION=add",
            "SUBSYSTEM=net",
        ])));
        // A subsystem that only starts like a watched one.
        assert!(!matters(&message(&[
            "change@/x",
            "SUBSYSTEM=power_supply_x"
        ])));
    }

    #[test]
    fn what_is_not_a_kernel_uevent_does_not() {
        assert!(!matters(b""));
        assert!(!matters(&message(&["libudev", "SUBSYSTEM=power_supply"])));
    }
}
