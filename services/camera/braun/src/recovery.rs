// Only a live Xperia preview may recover. Other I/O errors and photo bursts
// are never retried. Limit both consecutive failures and frequent resets.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Recovery {
    restarts: VecDeque<Instant>,
    pending: bool,
}

impl Recovery {
    pub(super) fn allow(&mut self, id: &str, err: std::io::ErrorKind, now: Instant) -> bool {
        if !matches!(id, "imx563" | "imx888" | "imx650" | "imx663")
            || err != std::io::ErrorKind::TimedOut
            || self.pending
        {
            return false;
        }
        self.restarts
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if self.restarts.len() >= 5 {
            return false;
        }
        self.restarts.push_back(now);
        self.pending = true;
        true
    }

    pub(super) fn delivered(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind::*;

    #[test]
    fn bounded_and_sensor_specific() {
        let mut r = Recovery::default();
        let t = Instant::now();
        assert!(!r.allow("imx999", TimedOut, t));
        let mut main = Recovery::default();
        assert!(main.allow("imx888", TimedOut, t));
        assert!(!main.allow("imx888", TimedOut, t));
        assert!(main.delivered());
        assert!(!main.allow("imx888", PermissionDenied, t));
        assert!(!r.allow("imx563", PermissionDenied, t));
        assert!(!r.delivered());
        for _ in 0..5 {
            assert!(r.allow("imx563", TimedOut, t));
            assert!(!r.allow("imx563", TimedOut, t + Duration::from_millis(50)));
            assert!(r.delivered());
        }
        assert!(!r.allow("imx563", TimedOut, t + Duration::from_secs(59)));
        assert!(r.allow("imx563", TimedOut, t + Duration::from_secs(60)));
        assert!(!r.allow("imx563", TimedOut, t + Duration::from_secs(130)));
    }
}
