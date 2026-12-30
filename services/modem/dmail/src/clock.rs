//! When something happened, kept so that setting the clock does not move it.
//!
//! A phone whose real-time clock lost the date starts in 1970 and jumps to the
//! present once the network gives the time, often after mobile data came up. A
//! date kept from before the jump would stay in 1970. So dmail keeps a
//! `Moment`, makes a date of it when it gives it out, and gives it out again
//! when the clock was set (`ClockWatch`).

use std::io;
use std::ops::Add;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use async_io::Async;

const SECOND: i64 = 1_000_000_000;

/// A time on CLOCK_BOOTTIME, in nanoseconds: nobody sets that clock, and it
/// goes on while the phone sleeps, where `Instant` stands still. The default is
/// `NEVER`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment(Option<i64>);

impl Moment {
    pub const NEVER: Self = Self(None);

    pub fn now() -> Self {
        Self(Some(read(libc::CLOCK_BOOTTIME)))
    }

    /// The Unix time, by the clock as it is set now; 0 for `NEVER`.
    pub fn date(self) -> i64 {
        self.date_from(boot_date())
    }

    fn date_from(self, boot_date: i64) -> i64 {
        self.0.map_or(0, |t| (boot_date + t).div_euclid(SECOND))
    }
}

impl Add<Duration> for Moment {
    type Output = Self;

    fn add(self, d: Duration) -> Self {
        Self(self.0.map(|t| t + d.as_nanos() as i64))
    }
}

/// When the phone started, in Unix nanoseconds by the clock as it is set now.
/// It changes only when the clock is set: both clocks count sleep, and NTP's
/// small corrections go to both.
fn boot_date() -> i64 {
    read(libc::CLOCK_REALTIME) - read(libc::CLOCK_BOOTTIME)
}

fn read(clock: libc::clockid_t) -> i64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is writable; Linux has both clocks asked for here.
    unsafe { libc::clock_gettime(clock, &raw mut t) };
    t.tv_sec * SECOND + t.tv_nsec
}

/// Tells when the clock was set.
pub struct ClockWatch {
    timer: Async<OwnedFd>,
    boot_date: i64,
}

impl ClockWatch {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; the fd is owned from here on.
        let fd = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd was just opened and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // A timer that never runs out, for what the kernel does to it when the
        // clock is set.
        let never = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: libc::time_t::MAX,
                tv_nsec: 0,
            },
        };
        let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
        // SAFETY: never is a valid itimerspec; the old value is not asked for.
        let set = unsafe {
            libc::timerfd_settime(
                fd.as_raw_fd(),
                flags,
                &raw const never,
                std::ptr::null_mut(),
            )
        };
        if set < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            timer: Async::new(fd)?,
            boot_date: boot_date(),
        })
    }

    /// Waits until the clock was set to a second or more from where it was.
    pub async fn set(&mut self) -> io::Result<()> {
        loop {
            let read = self.timer.read_with(|fd| {
                let mut count = 0u64;
                // SAFETY: count is writable for the 8 bytes a timerfd gives.
                match unsafe { libc::read(fd.as_raw_fd(), (&raw mut count).cast(), 8) } {
                    -1 => Err(io::Error::last_os_error()),
                    _ => Ok(()),
                }
            });
            match read.await {
                // Also after sleep, which leaves the date of the boot alone.
                Err(e) if e.raw_os_error() == Some(libc::ECANCELED) => {}
                other => other?,
            }
            let boot_date = boot_date();
            if (boot_date - self.boot_date).abs() >= SECOND {
                self.boot_date = boot_date;
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_follows_the_clock_being_set() {
        // The session came up 40 s after a boot in May 1970.
        let since = Moment(Some(40 * SECOND));
        let in_1970 = 12_525_393 * SECOND;
        assert_eq!(since.date_from(in_1970), 12_525_433);
        // NTP sets the clock: the same moment, 40 s after a boot in 2026.
        let in_2026 = 1_798_549_200 * SECOND;
        assert_eq!(since.date_from(in_2026), 1_798_549_240);
        assert_eq!(Moment::NEVER.date_from(in_2026), 0);
    }

    #[test]
    fn now_is_now() {
        let unix = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        let (now, soon) = (Moment::now(), Moment::now() + Duration::from_secs(60));
        assert!((now.date() - unix).abs() <= 1);
        assert!((soon.date() - unix - 60).abs() <= 1);
        assert_eq!(Moment::default(), Moment::NEVER);
    }

    #[test]
    fn a_clock_left_alone_is_not_set() {
        let mut watch = ClockWatch::new().unwrap();
        let set = async { Some(watch.set().await) };
        let later = async {
            async_io::Timer::after(Duration::from_millis(50)).await;
            None
        };
        let first = futures_lite::future::block_on(futures_lite::future::or(set, later));
        assert!(first.is_none());
    }
}
